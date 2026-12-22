import { afterEach, describe, expect, it, vi } from "vitest";

const handleAssetLoadFailure = vi.hoisted(() => vi.fn(async () => true));
vi.mock("@/lib/appBuild", async (orig) => ({ ...(await orig<typeof import("@/lib/appBuild")>()), handleAssetLoadFailure }));

class FakeWorker {
  static last: FakeWorker | null = null;
  onmessage: ((e: MessageEvent) => void) | null = null;
  onerror: ((e: { message: string }) => void) | null = null;
  constructor() {
    FakeWorker.last = this;
  }
  postMessage() {}
}

afterEach(() => vi.unstubAllGlobals());

describe("the PGP worker failing to load", () => {
  it("rejects the call and checks for a new build when importScripts failed", async () => {
    vi.stubGlobal("Worker", FakeWorker);
    const { generateKey } = await import("../client");
    const p = generateKey({ email: "a@example.com", name: "A", passphrase: "x" });
    FakeWorker.last!.onerror!({
      message:
        "Uncaught NetworkError: Failed to execute 'importScripts' on 'WorkerGlobalScope': The script at 'https://mail.example.com/_next/static/chunks/turbopack-old.js' failed to load.",
    });
    await expect(p).rejects.toThrow(/PGP worker error/);
    expect(handleAssetLoadFailure).toHaveBeenCalledTimes(1);
  });

  it("does not check for an error of the PGP code itself", async () => {
    handleAssetLoadFailure.mockClear();
    vi.stubGlobal("Worker", FakeWorker);
    const { generateKey } = await import("../client");
    const p = generateKey({ email: "a@example.com", name: "A", passphrase: "x" });
    FakeWorker.last!.onerror!({ message: "Uncaught TypeError: x is not a function" });
    await expect(p).rejects.toThrow(/PGP worker error/);
    expect(handleAssetLoadFailure).not.toHaveBeenCalled();
  });
});
