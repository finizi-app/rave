// @vitest-environment node
import { beforeAll, describe, expect, it } from "vitest";
import * as openpgp from "openpgp";
import {
  armorHeaders,
  contentTypeOf,
  decodeCharset,
  knownCharset,
  decryptFile,
  decryptInlineText,
  decryptedFileName,
  encodeCharset,
  encryptFile,
  escapeFromLines,
  hasInlinePgp,
  messageHasInlinePgp,
  pgpDataKind,
  signCleartext,
  signFile,
  splitInlinePgp,
  verifyCleartext,
} from "../inline";
import { buildInlinePgp } from "../inlineSend";

type Pair = { priv: string; pub: string };
const PASS = "correct horse battery";
let anna: Pair;
let bob: Pair;
let eve: Pair;

async function keyPair(name: string): Promise<Pair> {
  const { privateKey, publicKey } = await openpgp.generateKey({
    type: "curve25519",
    userIDs: [{ name, email: `${name.toLowerCase()}@example.com` }],
    passphrase: PASS,
    format: "armored",
  });
  return { priv: privateKey, pub: publicKey };
}

beforeAll(async () => {
  [anna, bob, eve] = await Promise.all([keyPair("Anna"), keyPair("Bob"), keyPair("Eve")]);
}, 60_000);

/** As compose encrypts the text (the worker's `encrypt`): for Bob, signed by Anna. */
async function encryptText(text: string, sign = true): Promise<string> {
  const signingKeys = sign
    ? await openpgp.decryptKey({ privateKey: await openpgp.readPrivateKey({ armoredKey: anna.priv }), passphrase: PASS })
    : undefined;
  return String(
    await openpgp.encrypt({
      message: await openpgp.createMessage({ text }),
      encryptionKeys: [await openpgp.readKey({ armoredKey: bob.pub })],
      signingKeys,
      format: "armored",
    }),
  );
}

describe("finding inline PGP", () => {
  it("splits text around signed and encrypted blocks", async () => {
    const signed = (await signCleartext({ privateKeyArmored: anna.priv, passphrase: PASS, text: "Signed words" })).cleartext;
    const encrypted = await encryptText("Secret words");
    const body = `Hello Bob,\n\n${signed}\nUnsigned middle\n${encrypted}\n-- \nFooter added by a list\n`;
    expect(hasInlinePgp(body)).toBe(true);
    const parts = splitInlinePgp(body);
    expect(parts.map((p) => p.kind)).toEqual(["text", "signed", "text", "encrypted", "text"]);
    expect(parts[0]).toEqual({ kind: "text", text: "Hello Bob,\n" });
    expect(parts[2]).toEqual({ kind: "text", text: "\nUnsigned middle" });
    expect(parts[4]).toEqual({ kind: "text", text: "\n-- \nFooter added by a list\n" });
  });

  it("leaves quoted and unfinished blocks as text", () => {
    const quoted = "> -----BEGIN PGP MESSAGE-----\n> abc\n> -----END PGP MESSAGE-----\n";
    expect(hasInlinePgp(quoted)).toBe(false);
    expect(splitInlinePgp(quoted)).toEqual([{ kind: "text", text: quoted }]);
    const unfinished = "-----BEGIN PGP SIGNED MESSAGE-----\nHash: SHA256\n\nNo signature follows\n";
    expect(splitInlinePgp(unfinished).every((p) => p.kind === "text")).toBe(true);
  });

  it("finds armor in HTML too, for replies", () => {
    expect(messageHasInlinePgp({ text: null, html: "<pre>-----BEGIN PGP MESSAGE-----\n...</pre>" })).toBe(true);
    expect(messageHasInlinePgp({ text: "plain", html: "<p>plain</p>" })).toBe(false);
  });

  it("reads armor headers", () => {
    const h = armorHeaders("-----BEGIN PGP MESSAGE-----\nVersion: GnuPG v2\nCharset: ISO-8859-1\n\nabc\n");
    expect(h.get("charset")).toBe("ISO-8859-1");
    expect(h.get("version")).toBe("GnuPG v2");
  });
});

describe("cleartext signatures", () => {
  it("verifies a signed block against the sender's key", async () => {
    const { cleartext } = await signCleartext({ privateKeyArmored: anna.priv, passphrase: PASS, text: "Grüße aus Köln\nZeile zwei" });
    expect(cleartext).toMatch(/^-----BEGIN PGP SIGNED MESSAGE-----\nHash: /);
    const r = await verifyCleartext(cleartext, anna.pub);
    expect(r).toEqual({ verified: "valid", text: "Grüße aus Köln\nZeile zwei" });
  });

  it("calls changed text invalid", async () => {
    const { cleartext } = await signCleartext({ privateKeyArmored: anna.priv, passphrase: PASS, text: "Pay 10 EUR to Anna" });
    const tampered = cleartext.replace("10 EUR", "9000 EUR");
    const r = await verifyCleartext(tampered, anna.pub);
    expect(r.verified).toBe("invalid");
    expect(r.text).toBe("Pay 9000 EUR to Anna");
  });

  it("calls a signature by another key invalid, and one without a key no_key", async () => {
    const { cleartext } = await signCleartext({ privateKeyArmored: eve.priv, passphrase: PASS, text: "I am Anna" });
    expect((await verifyCleartext(cleartext, anna.pub)).verified).toBe("invalid");
    expect(await verifyCleartext(cleartext, undefined)).toEqual({ verified: "no_key", text: "I am Anna" });
  });

  it("undoes dash-escaping and escapes From lines so mbox servers cannot break it", async () => {
    const text = "-----Original Message-----\nFrom here on\n- a list\n-- \nAnna";
    const { cleartext } = await signCleartext({ privateKeyArmored: anna.priv, passphrase: PASS, text });
    expect(cleartext).toContain("\n- -----Original Message-----\n");
    expect(cleartext).toContain("\n- From here on\n");
    expect(cleartext).toContain("\n- - a list\n");
    expect(cleartext).not.toMatch(/^From /m);
    // Trailing spaces are not part of a cleartext signature (RFC 4880 §7.1).
    expect(await verifyCleartext(cleartext, anna.pub)).toEqual({ verified: "valid", text: text.replace("-- \n", "--\n") });
    // CRLF as it may arrive.
    expect((await verifyCleartext(cleartext.replace(/\n/g, "\r\n"), anna.pub)).verified).toBe("valid");
    expect(escapeFromLines("-----BEGIN PGP SIGNED MESSAGE-----\n\nFrom x\n-----BEGIN PGP SIGNATURE-----\nFrom y")).toBe(
      "-----BEGIN PGP SIGNED MESSAGE-----\n\n- From x\n-----BEGIN PGP SIGNATURE-----\nFrom y",
    );
  });

  it("checks a signature made over Latin-1 text, a Charset header too", async () => {
    const text = "Grüße aus Köln";
    const latin1 = encodeCharset(text, "iso-8859-1")!;
    const key = await openpgp.decryptKey({ privateKey: await openpgp.readPrivateKey({ armoredKey: anna.priv }), passphrase: PASS });
    const sig = String(
      await openpgp.sign({ message: await openpgp.createMessage({ binary: latin1 }), signingKeys: key, detached: true }),
    );
    const block = `-----BEGIN PGP SIGNED MESSAGE-----\nHash: SHA512\nCharset: ISO-8859-1\n\n${text}\n${sig}`;
    expect(await verifyCleartext(block, anna.pub)).toEqual({ verified: "valid", text });
    expect((await verifyCleartext(block.replace("Köln", "Bonn"), anna.pub)).verified).toBe("invalid");
  });

  it("encodes and decodes charsets", () => {
    expect(Array.from(encodeCharset("ä€", "windows-1252")!)).toEqual([0xe4, 0x80]);
    expect(encodeCharset("€", "iso-8859-1")).toBeNull();
    expect(encodeCharset("x", "koi8-r")).toBeNull();
    expect(decodeCharset(new Uint8Array([0x47, 0x72, 0xfc, 0xdf, 0x65]), "ISO-8859-1")).toBe("Grüße");
    // Not UTF-8 and no charset: Windows-1252.
    expect(decodeCharset(new Uint8Array([0xfc]), undefined)).toBe("ü");
    // Only UTF-8, ISO-8859-1 and Windows-1252 are taken from the armor: others read as UTF-8.
    const utf8 = new TextEncoder().encode("Grüße");
    expect(decodeCharset(utf8, "UTF-16LE")).toBe("Grüße");
    expect(decodeCharset(utf8, "iso-2022-jp")).toBe("Grüße");
    expect(decodeCharset(new Uint8Array([0x80]), "CP1252")).toBe("€");
    expect(knownCharset(" Windows_1252 ")).toBe("windows-1252");
    expect(knownCharset("utf-16")).toBeUndefined();
  });
});

describe("encrypted blocks", () => {
  it("decrypts with the recipient's key and checks the signature inside", async () => {
    const armored = await encryptText("Geheim: Grüße");
    expect(await decryptInlineText({ privateKeyArmored: bob.priv, passphrase: PASS, armored, senderPublicKeyArmored: anna.pub })).toEqual({
      text: "Geheim: Grüße",
      verified: "valid",
    });
    expect((await decryptInlineText({ privateKeyArmored: bob.priv, passphrase: PASS, armored })).verified).toBe("no_key");
    expect(
      (await decryptInlineText({ privateKeyArmored: bob.priv, passphrase: PASS, armored, senderPublicKeyArmored: eve.pub })).verified,
    ).toBe("invalid");
    expect((await decryptInlineText({ privateKeyArmored: bob.priv, passphrase: PASS, armored: await encryptText("x", false) })).verified).toBe(
      "unsigned",
    );
  });

  it("fails with a wrong passphrase or another key", async () => {
    const armored = await encryptText("Secret");
    await expect(decryptInlineText({ privateKeyArmored: bob.priv, passphrase: "wrong", armored })).rejects.toThrow();
    await expect(decryptInlineText({ privateKeyArmored: eve.priv, passphrase: PASS, armored })).rejects.toThrow();
  });

  it("decodes Latin-1 text when the armor says so", async () => {
    const latin1 = encodeCharset("Grüße", "iso-8859-1")!;
    const armored = String(
      await openpgp.encrypt({
        message: await openpgp.createMessage({ binary: latin1 }),
        encryptionKeys: [await openpgp.readKey({ armoredKey: bob.pub })],
        format: "armored",
      }),
    ).replace("-----BEGIN PGP MESSAGE-----\n", "-----BEGIN PGP MESSAGE-----\nCharset: ISO-8859-1\n");
    expect((await decryptInlineText({ privateKeyArmored: bob.priv, passphrase: PASS, armored })).text).toBe("Grüße");
  });

  it("reads the text as UTF-8 when the armor names another charset", async () => {
    const armored = (await encryptText("Grüße", false)).replace(
      "-----BEGIN PGP MESSAGE-----\n",
      "-----BEGIN PGP MESSAGE-----\nCharset: UTF-16LE\n",
    );
    expect((await decryptInlineText({ privateKeyArmored: bob.priv, passphrase: PASS, armored })).text).toBe("Grüße");
  });
});

describe("files", () => {
  const pdf = new Uint8Array([0x25, 0x50, 0x44, 0x46, 0x00, 0xff, 0x10]);

  it("encrypts a file on its own and decrypts it back, binary and armored", async () => {
    const { data } = await encryptFile({
      publicKeyArmoreds: [bob.pub],
      data: pdf,
      filename: "Bericht.pdf",
      privateKeyArmored: anna.priv,
      passphrase: PASS,
    });
    const back = await decryptFile({ privateKeyArmored: bob.priv, passphrase: PASS, data, filename: "Bericht.pdf.pgp", senderPublicKeyArmored: anna.pub });
    expect(back).toEqual({ filename: "Bericht.pdf", contentType: "application/pdf", data: pdf, verified: "valid" });

    const armored = String(
      await openpgp.encrypt({
        message: await openpgp.createMessage({ binary: pdf }),
        encryptionKeys: [await openpgp.readKey({ armoredKey: bob.pub })],
        format: "armored",
      }),
    );
    const fromAsc = await decryptFile({
      privateKeyArmored: bob.priv,
      passphrase: PASS,
      data: new TextEncoder().encode(armored),
      filename: "scan.png.asc",
    });
    expect(fromAsc?.filename).toBe("scan.png");
    expect(fromAsc?.data).toEqual(pdf);
    expect(fromAsc?.verified).toBe("unsigned");
  });

  it("skips an .asc that is a key, not a message", async () => {
    const r = await decryptFile({ privateKeyArmored: bob.priv, passphrase: PASS, data: new TextEncoder().encode(anna.pub), filename: "anna.asc" });
    expect(r).toBeNull();
  });

  it("signs a file with a detached signature gpg can check", async () => {
    const { signature } = await signFile({ privateKeyArmored: anna.priv, passphrase: PASS, data: pdf });
    const result = await openpgp.verify({
      message: await openpgp.createMessage({ binary: pdf }),
      signature: await openpgp.readSignature({ armoredSignature: signature }),
      verificationKeys: await openpgp.readKey({ armoredKey: anna.pub }),
    });
    await expect(result.signatures[0].verified).resolves.toBe(true);
  });

  it("tells encrypted files from signatures and keys by their data", async () => {
    const bobKey = await openpgp.readKey({ armoredKey: bob.pub });
    const annaPriv = await openpgp.decryptKey({ privateKey: await openpgp.readPrivateKey({ armoredKey: anna.priv }), passphrase: PASS });
    const { data: encrypted } = await encryptFile({ publicKeyArmoreds: [bob.pub], data: pdf, filename: "a.pdf" });
    expect(pgpDataKind(encrypted)).toBe("encrypted");
    const armoredMsg = String(await openpgp.encrypt({ message: await openpgp.createMessage({ binary: pdf }), encryptionKeys: [bobKey], format: "armored" }));
    expect(pgpDataKind(new TextEncoder().encode(armoredMsg))).toBe("encrypted");
    const withPassword = await openpgp.encrypt({ message: await openpgp.createMessage({ binary: pdf }), passwords: ["pw"], format: "binary" });
    expect(pgpDataKind(withPassword as Uint8Array)).toBe("encrypted");
    // A detached signature, binary (release.tar.gz.gpg / .sig) and armored (.asc).
    const sigBin = await openpgp.sign({ message: await openpgp.createMessage({ binary: pdf }), signingKeys: annaPriv, detached: true, format: "binary" });
    expect(pgpDataKind(sigBin as Uint8Array)).toBe("signature");
    const { signature } = await signFile({ privateKeyArmored: anna.priv, passphrase: PASS, data: pdf });
    expect(pgpDataKind(new TextEncoder().encode(signature))).toBe("signature");
    // A signed (not encrypted) message.
    const signedOnly = await openpgp.sign({ message: await openpgp.createMessage({ binary: pdf }), signingKeys: annaPriv, format: "armored" });
    expect(pgpDataKind(new TextEncoder().encode(String(signedOnly)))).toBe("signed");
    // Keys: armored and binary (pubkey.gpg).
    expect(pgpDataKind(new TextEncoder().encode(anna.pub))).toBe("key");
    expect(pgpDataKind(bobKey.write())).toBe("key");
    expect(pgpDataKind(pdf)).toBe("unknown");
    expect(pgpDataKind(new Uint8Array())).toBe("unknown");
  });

  it("names decrypted files", () => {
    expect(decryptedFileName("a.pdf.gpg", undefined)).toBe("a.pdf");
    expect(decryptedFileName("a.pdf.pgp", "_CONSOLE")).toBe("a.pdf");
    expect(decryptedFileName("x.pgp", "../../etc/Real Name.txt")).toBe("Real Name.txt");
    expect(contentTypeOf("Real Name.TXT")).toBe("text/plain");
    expect(contentTypeOf("blob")).toBe("application/octet-stream");
  });
});

describe("building an inline-PGP send", () => {
  const files = [{ id: "f1", filename: "Bericht.pdf", contentType: "application/pdf" }];
  const pdf = new Uint8Array([1, 2, 3, 250]);
  const load = async () => pdf;
  // The worker's functions, run here (the module's own, not through a Worker).
  const crypto = {
    encryptMessage: async (p: { publicKeyArmoreds: string[]; content: string; privateKeyArmored?: string; passphrase?: string }) => {
      const signingKeys = p.privateKeyArmored
        ? await openpgp.decryptKey({ privateKey: await openpgp.readPrivateKey({ armoredKey: p.privateKeyArmored }), passphrase: p.passphrase! })
        : undefined;
      const ciphertext = await openpgp.encrypt({
        message: await openpgp.createMessage({ text: p.content }),
        encryptionKeys: await Promise.all(p.publicKeyArmoreds.map((a) => openpgp.readKey({ armoredKey: a }))),
        signingKeys,
        format: "armored",
      });
      return { ciphertext: String(ciphertext) };
    },
    encryptFile,
    signCleartext,
    signFile,
  };
  const b64 = (s: string) => Uint8Array.from(atob(s), (c) => c.charCodeAt(0));

  it("encrypts the text and each file as name.pgp", async () => {
    const req = await buildInlinePgp({
      mode: "encrypt",
      text: "Hej Bob\nFrom Anna",
      draftId: "d1",
      files,
      privateKeyArmored: anna.priv,
      passphrase: PASS,
      publicKeyArmoreds: [bob.pub, anna.pub],
      load,
      crypto,
    });
    expect(req).toMatchObject({ mode: "encrypt", inline: true, signature: null, signed_part: null });
    expect(req.ciphertext).toMatch(/^-----BEGIN PGP MESSAGE-----/);
    expect(req.files.map((f) => [f.filename, f.content_type])).toEqual([["Bericht.pdf.pgp", "application/octet-stream"]]);
    const text = await decryptInlineText({ privateKeyArmored: bob.priv, passphrase: PASS, armored: req.ciphertext!, senderPublicKeyArmored: anna.pub });
    expect(text).toEqual({ text: "Hej Bob\nFrom Anna", verified: "valid" });
    const file = await decryptFile({ privateKeyArmored: bob.priv, passphrase: PASS, data: b64(req.files[0].data), filename: "Bericht.pdf.pgp" });
    expect(file?.data).toEqual(pdf);
    expect(file?.filename).toBe("Bericht.pdf");
  });

  it("signs the text as cleartext and sends each file with its .sig", async () => {
    const req = await buildInlinePgp({ mode: "sign", text: "Hej Bob", draftId: "d1", files, privateKeyArmored: anna.priv, passphrase: PASS, load, crypto });
    expect(req).toMatchObject({ mode: "sign", inline: true, ciphertext: null });
    expect((await verifyCleartext(req.signature!, anna.pub)).verified).toBe("valid");
    expect(req.files.map((f) => [f.filename, f.content_type])).toEqual([
      ["Bericht.pdf", "application/pdf"],
      ["Bericht.pdf.sig", "application/pgp-signature"],
    ]);
    expect(b64(req.files[0].data)).toEqual(pdf);
    const sig = new TextDecoder().decode(b64(req.files[1].data));
    const result = await openpgp.verify({
      message: await openpgp.createMessage({ binary: pdf }),
      signature: await openpgp.readSignature({ armoredSignature: sig }),
      verificationKeys: await openpgp.readKey({ armoredKey: anna.pub }),
    });
    await expect(result.signatures[0].verified).resolves.toBe(true);
  });

  it("needs a saved draft for files", async () => {
    await expect(
      buildInlinePgp({ mode: "sign", text: "x", draftId: null, files, privateKeyArmored: anna.priv, passphrase: PASS, load, crypto }),
    ).rejects.toThrow();
  });
});
