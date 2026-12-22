import * as openpgp from 'openpgp';
import type { DecryptResult, SignResult } from '@/types/pgp';
import { micalgOf, readDecryptedBody } from './mime';
import { decryptFile, decryptInlineText, encryptFile, signCleartext, signFile, verifyCleartext } from './inline';
import { keyForAddress } from './keyForAddress';

type WorkerRequest =
  | { type: 'generate'; name: string; email: string; passphrase: string }
  | {
      type: 'decrypt';
      privateKeyArmored: string;
      passphrase: string;
      ciphertext: string;
      /** Optional sender public key (armored) for verifying an embedded signature. */
      senderPublicKeyArmored?: string;
    }
  /** part: the MIME body to sign as it is (from POST /api/messages/pgp-body). */
  | { type: 'sign'; privateKeyArmored: string; passphrase: string; part: string }
  | { type: 'verify'; publicKeyArmored: string; contentB64: string; signature: string }
  /** From a key server: the first usable key whose user IDs carry `email`, armored, or null. */
  | { type: 'keyForAddress'; armored: string; email: string }
  | {
      type: 'encrypt';
      publicKeyArmoreds: string[];
      content: string;
      privateKeyArmored?: string;
      passphrase?: string;
    }
  // Inline PGP (lib/pgp/inline.ts).
  | { type: 'verifyCleartext'; armored: string; publicKeyArmored?: string }
  | { type: 'decryptInline'; privateKeyArmored: string; passphrase: string; armored: string; senderPublicKeyArmored?: string }
  | {
      type: 'decryptFile';
      privateKeyArmored: string;
      passphrase: string;
      data: Uint8Array;
      filename: string;
      senderPublicKeyArmored?: string;
    }
  | { type: 'signCleartext'; privateKeyArmored: string; passphrase: string; text: string }
  | {
      type: 'encryptFile';
      publicKeyArmoreds: string[];
      data: Uint8Array;
      filename: string;
      privateKeyArmored?: string;
      passphrase?: string;
    }
  | { type: 'signFile'; privateKeyArmored: string; passphrase: string; data: Uint8Array };

type WorkerResponse =
  | { id: string; ok: true; result: unknown }
  | { id: string; ok: false; error: string };

self.onmessage = async (event: MessageEvent<{ id: string } & WorkerRequest>) => {
  const { id, ...req } = event.data;
  try {
    let result: unknown;

    if (req.type === 'generate') {
      const { privateKey, publicKey } = await openpgp.generateKey({
        type: 'curve25519',
        userIDs: [{ name: req.name, email: req.email }],
        passphrase: req.passphrase,
        format: 'armored',
      });
      const pubKeyObj = await openpgp.readKey({ armoredKey: publicKey });
      result = {
        privateKeyArmored: privateKey,
        publicKeyArmored: publicKey,
        fingerprint: pubKeyObj.getFingerprint().toUpperCase(),
      };
    } else if (req.type === 'decrypt') {
      const privKey = await openpgp.decryptKey({
        privateKey: await openpgp.readPrivateKey({ armoredKey: req.privateKeyArmored }),
        passphrase: req.passphrase,
      });
      // Use the sender's public key for embedded signature verification when available.
      // Falling back to the recipient's own key would only work for self-sent mail.
      const verificationKey = req.senderPublicKeyArmored
        ? await openpgp.readKey({ armoredKey: req.senderPublicKeyArmored })
        : undefined;
      const message = await openpgp.readMessage({ armoredMessage: req.ciphertext });
      const { data: text, signatures } = await openpgp.decrypt({
        message,
        decryptionKeys: privKey,
        verificationKeys: verificationKey ? [verificationKey] : undefined,
      });
      let verified: DecryptResult['verified'] = 'unsigned';
      if (signatures.length > 0) {
        if (!verificationKey) {
          verified = 'no_key';
        } else {
          const ok = await signatures[0].verified.catch(() => false);
          verified = ok ? 'valid' : 'invalid';
        }
      }
      const decryptResult: DecryptResult = {
        ...readDecryptedBody(String(text)),
        verified,
      };
      result = decryptResult;
    } else if (req.type === 'sign') {
      const privKey = await openpgp.decryptKey({
        privateKey: await openpgp.readPrivateKey({ armoredKey: req.privateKeyArmored }),
        passphrase: req.passphrase,
      });
      // RFC 3156: the signature covers the first MIME part, headers and all,
      // byte for byte; the server sends this part as it is.
      const message = await openpgp.createMessage({ binary: new TextEncoder().encode(req.part) });
      const signature = await openpgp.sign({
        message,
        signingKeys: privKey,
        detached: true,
        format: 'armored',
      });
      const signResult: SignResult = {
        signature: String(signature),
        micalg: await micalgOf(String(signature)),
      };
      result = signResult;
    } else if (req.type === 'verify') {
      const pubKey = await openpgp.readKey({ armoredKey: req.publicKeyArmored });
      // RFC 3156: signatures are over raw MIME bytes, not text. Decode base64 to binary.
      const rawBytes = Uint8Array.from(atob(req.contentB64), (c) => c.charCodeAt(0));
      const message = await openpgp.createMessage({ binary: rawBytes });
      const sig = await openpgp.readSignature({ armoredSignature: req.signature });
      const verifyResult = await openpgp.verify({
        message,
        signature: sig,
        verificationKeys: pubKey,
      });
      const valid = await verifyResult.signatures[0]?.verified.catch(() => false);
      result = { verified: valid ? 'valid' : 'invalid' };
    } else if (req.type === 'keyForAddress') {
      result = await keyForAddress(req.armored, req.email);
    } else if (req.type === 'encrypt') {
      const pubKeys = await Promise.all(
        req.publicKeyArmoreds.map((a) => openpgp.readKey({ armoredKey: a })),
      );
      let signingKey: openpgp.PrivateKey | undefined;
      if (req.privateKeyArmored && req.passphrase) {
        signingKey = await openpgp.decryptKey({
          privateKey: await openpgp.readPrivateKey({ armoredKey: req.privateKeyArmored }),
          passphrase: req.passphrase,
        });
      }
      // content: the whole MIME body (from POST /api/messages/pgp-body).
      const message = await openpgp.createMessage({ text: req.content });
      const ciphertext = await openpgp.encrypt({
        message,
        encryptionKeys: pubKeys,
        signingKeys: signingKey ? [signingKey] : undefined,
        format: 'armored',
      });
      result = { ciphertext: String(ciphertext) };
    } else if (req.type === 'verifyCleartext') {
      result = await verifyCleartext(req.armored, req.publicKeyArmored);
    } else if (req.type === 'decryptInline') {
      result = await decryptInlineText(req);
    } else if (req.type === 'decryptFile') {
      result = await decryptFile(req);
    } else if (req.type === 'signCleartext') {
      result = await signCleartext(req);
    } else if (req.type === 'encryptFile') {
      result = await encryptFile(req);
    } else if (req.type === 'signFile') {
      result = await signFile(req);
    }

    self.postMessage({ id, ok: true, result } satisfies WorkerResponse);
  } catch (e) {
    self.postMessage({ id, ok: false, error: String(e) } satisfies WorkerResponse);
  }
};

