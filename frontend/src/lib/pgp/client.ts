"use client";

import type { DecryptResult, SignResult } from '@/types/pgp';
import { randomUUID } from "@/lib/uuid";
import { handleAssetLoadFailure, isAssetLoadError } from "@/lib/appBuild";

type PendingRequest = {
  resolve: (value: unknown) => void;
  reject: (reason: Error) => void;
};

type WorkerMessage =
  | { id: string; ok: true; result: unknown }
  | { id: string; ok: false; error: string };

// Singleton worker instance, initialized on first use.
let worker: Worker | null = null;
const pending = new Map<string, PendingRequest>();

function getWorker(): Worker {
  if (!worker) {
    worker = new Worker(new URL('./worker.ts', import.meta.url));
    worker.onmessage = (event: MessageEvent<WorkerMessage>) => {
      const msg = event.data;
      const handlers = pending.get(msg.id);
      if (!handlers) return;
      pending.delete(msg.id);
      if (msg.ok) {
        handlers.resolve(msg.result);
      } else {
        handlers.reject(new Error(msg.error));
      }
    };
    worker.onerror = (err) => {
      // Reject all pending requests if the worker crashes.
      const error = new Error(`PGP worker error: ${err.message}`);
      // Its scripts did not load: after a deploy the tab may still run the
      // previous build, whose worker chunks are gone. Switch to the new one
      // (reload once, or offer to).
      if (isAssetLoadError(err.message) || !err.message) void handleAssetLoadFailure();
      for (const handlers of pending.values()) {
        handlers.reject(error);
      }
      pending.clear();
      worker = null;
    };
  }
  return worker;
}

function call<T>(request: Record<string, unknown>): Promise<T> {
  const id = randomUUID();
  return new Promise<T>((resolve, reject) => {
    pending.set(id, {
      resolve: resolve as (value: unknown) => void,
      reject,
    });
    try {
      getWorker().postMessage({ id, ...request });
    } catch (e) {
      pending.delete(id);
      reject(e instanceof Error ? e : new Error(String(e)));
    }
  });
}

export function generateKey(params: {
  email: string;
  name: string;
  passphrase: string;
}): Promise<{ privateKeyArmored: string; publicKeyArmored: string; fingerprint: string }> {
  return call({ type: 'generate', ...params });
}

export function decryptMessage(params: {
  privateKeyArmored: string;
  passphrase: string;
  ciphertext: string;
  /** Sender's public key (armored) for verifying an embedded signature. */
  senderPublicKeyArmored?: string;
}): Promise<DecryptResult> {
  return call({ type: 'decrypt', ...params });
}

export function signContent(params: {
  privateKeyArmored: string;
  passphrase: string;
  /** The MIME body to sign as it is (POST /api/messages/pgp-body). */
  part: string;
}): Promise<SignResult> {
  return call({ type: 'sign', ...params });
}

export function verifySignature(params: {
  publicKeyArmored: string;
  /** Base64-encoded raw MIME bytes of the signed body part (RFC 3156). */
  contentB64: string;
  signature: string;
}): Promise<{ verified: 'valid' | 'invalid' }> {
  return call({ type: 'verify', ...params });
}

export function encryptMessage(params: {
  publicKeyArmoreds: string[];
  content: string;
  privateKeyArmored?: string;
  passphrase?: string;
}): Promise<{ ciphertext: string }> {
  return call({ type: 'encrypt', ...params });
}

// Inline PGP (lib/pgp/inline.ts): armored blocks in the text, files one by one.

export function verifyCleartext(params: {
  armored: string;
  publicKeyArmored?: string;
}): Promise<{ verified: 'valid' | 'invalid' | 'no_key'; text: string }> {
  return call({ type: 'verifyCleartext', ...params });
}

export function decryptInline(params: {
  privateKeyArmored: string;
  passphrase: string;
  armored: string;
  senderPublicKeyArmored?: string;
}): Promise<{ text: string; verified: DecryptResult['verified'] }> {
  return call({ type: 'decryptInline', ...params });
}

export function decryptFile(params: {
  privateKeyArmored: string;
  passphrase: string;
  data: Uint8Array;
  filename: string;
  senderPublicKeyArmored?: string;
}): Promise<{ filename: string; contentType: string; data: Uint8Array; verified: DecryptResult['verified'] } | null> {
  return call({ type: 'decryptFile', ...params });
}

export function signCleartext(params: {
  privateKeyArmored: string;
  passphrase: string;
  text: string;
}): Promise<{ cleartext: string }> {
  return call({ type: 'signCleartext', ...params });
}

export function encryptFile(params: {
  publicKeyArmoreds: string[];
  data: Uint8Array;
  filename: string;
  privateKeyArmored?: string;
  passphrase?: string;
}): Promise<{ data: Uint8Array }> {
  return call({ type: 'encryptFile', ...params });
}

export function signFile(params: {
  privateKeyArmored: string;
  passphrase: string;
  data: Uint8Array;
}): Promise<{ signature: string }> {
  return call({ type: 'signFile', ...params });
}

/** The key among `armored` (from a key server) whose user IDs carry `email`,
 *  armored, or null when none does. */
export function keyForAddress(params: { armored: string; email: string }): Promise<string | null> {
  return call({ type: 'keyForAddress', ...params });
}
