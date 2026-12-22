import { describe, it, expect, vi, beforeEach } from "vitest";
import type { ReactNode } from "react";
import { fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import type { MessageDetail } from "@/types/message";
import { InlinePgpView, encryptedAttachments, filesSummary, inlinePgpSource } from "../ReadingPane/InlinePgp";

const SIGNED = "-----BEGIN PGP SIGNED MESSAGE-----\nHash: SHA512\n\nSigned words\n-----BEGIN PGP SIGNATURE-----\n\nabc\n-----END PGP SIGNATURE-----\n";
const ENCRYPTED = "-----BEGIN PGP MESSAGE-----\n\nhIwD\n-----END PGP MESSAGE-----\n";

const crypto = vi.hoisted(() => ({
  verified: "valid" as "valid" | "invalid" | "no_key",
  decrypt: vi.fn(),
  decryptFile: vi.fn(),
  // Attachment data by id: a binary encrypted message unless set.
  files: {} as Record<string, Uint8Array>,
}));
// First packets: PKESK (new format, tag 1), a signature (old format, tag 2), a public key (tag 6).
const ENC_BIN = new Uint8Array([0xc1, 0x0c, 0x03]);
const SIG_BIN = new Uint8Array([0x89, 0x01, 0x33]);
const KEY_BIN = new Uint8Array([0x99, 0x01, 0x0d]);
const ascii = (s: string) => new TextEncoder().encode(s);

vi.mock("@/lib/pgp/client", () => ({
  verifyCleartext: async () => ({ verified: crypto.verified, text: "Signed words" }),
  decryptInline: crypto.decrypt,
  decryptFile: crypto.decryptFile,
}));
vi.mock("@/lib/pgp/lookup", () => ({
  lookupPublicKey: async () => ({ key: "KEY", source: "keys.openpgp.org" }),
}));
vi.mock("@/lib/api", async (orig) => ({
  ...(await orig<typeof import("@/lib/api")>()),
  apiGet: async (path: string) => {
    if (path === "/pgp/keys") return { keys: [{ id: "k1", identity_id: null, fingerprint: "F", public_key: "P", created_at: 0 }] };
    if (path === "/pgp/keys/k1") return { id: "k1", private_key_enc: "PRIV" };
    return {};
  },
  apiBytes: async (path: string) => ({ bytes: (crypto.files[path.split("/").pop()!] ?? ENC_BIN).slice().buffer, etag: null }),
}));

function message(text: string, attachments: MessageDetail["attachments"] = []): MessageDetail {
  return {
    uid: 7,
    folder_id: "INBOX",
    folder_name: "INBOX",
    from_address: "anna@example.com",
    text,
    html: null,
    attachments,
    pgp_status: null,
  } as unknown as MessageDetail;
}

function show(m: MessageDetail) {
  const client = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  const wrap = ({ children }: { children: ReactNode }) => <QueryClientProvider client={client}>{children}</QueryClientProvider>;
  return render(
    <InlinePgpView message={m} source={inlinePgpSource(m)} files={encryptedAttachments(m)} body={<div data-testid="plain-body" />} />,
    { wrapper: wrap },
  );
}

beforeEach(() => {
  // Decrypted files are shown from blob: URLs.
  let n = 0;
  URL.createObjectURL = vi.fn(() => `blob:file-${n++}`);
  URL.revokeObjectURL = vi.fn();
  crypto.verified = "valid";
  crypto.decrypt.mockReset();
  crypto.decryptFile.mockReset();
  crypto.files = {};
});

function att(id: string, filename: string, content_type = "application/octet-stream") {
  return { id, filename, content_type, size: 9, content_id: null, inline: false };
}

async function decryptWith(passphrase: string) {
  const box = await screen.findByTestId("inline-pgp-decrypt");
  fireEvent.change(within(box).getByLabelText("Key passphrase"), { target: { value: passphrase } });
  await waitFor(() => expect((within(box).getByRole("button", { name: /Decrypt/ }) as HTMLButtonElement).disabled).toBe(false));
  fireEvent.click(within(box).getByRole("button", { name: /Decrypt/ }));
  return box;
}

describe("inline PGP in the reading pane", () => {
  it("frames a signed part and marks the text around it as not signed", async () => {
    show(message(`Intro added by someone\n\n${SIGNED}\nFooter from the list\n`));
    const block = await screen.findByTestId("inline-pgp-block");
    await waitFor(() => expect(block.getAttribute("data-status")).toBe("valid"));
    expect(screen.getByTestId("inline-pgp").getAttribute("data-layout")).toBe("parts");
    expect(within(block).getByText("Signed words")).toBeTruthy();
    expect(within(block).getByText(/Signed by anna@example.com/)).toBeTruthy();
    // Where the key came from, as for PGP/MIME (WKD, else a key server).
    expect(block.textContent).toContain("key from keys.openpgp.org");
    // The unsigned text is outside the verified block, each piece marked.
    expect(within(block).queryByText(/Intro added/)).toBeNull();
    const loose = screen.getAllByTestId("inline-pgp-unprotected");
    expect(loose).toHaveLength(2);
    expect(within(loose[0]).getByText(/Intro added by someone/)).toBeTruthy();
    expect(within(loose[0]).getByText(/Not signed or encrypted/)).toBeTruthy();
    expect(within(loose[1]).getByText(/Footer from the list/)).toBeTruthy();
  });

  it("shows a changed signed part as invalid", async () => {
    crypto.verified = "invalid";
    show(message(`Hi\n${SIGNED}`));
    const block = await screen.findByTestId("inline-pgp-block");
    await waitFor(() => expect(block.getAttribute("data-status")).toBe("invalid"));
    expect(within(block).getByText("Invalid signature")).toBeTruthy();
  });

  it("shows a wholly signed message with the status line as for PGP/MIME", async () => {
    show(message(`\n${SIGNED}\n`));
    const status = await screen.findByTestId("inline-pgp-status");
    await waitFor(() => expect(status.getAttribute("data-status")).toBe("valid"));
    expect(screen.getByTestId("inline-pgp").getAttribute("data-layout")).toBe("whole");
    expect(screen.queryByTestId("inline-pgp-unprotected")).toBeNull();
    expect(await screen.findByText("Signed words")).toBeTruthy();
  });

  it("decrypts an encrypted part with the passphrase, the rest marked", async () => {
    crypto.decrypt.mockResolvedValue({ text: "Secret words", verified: "unsigned" });
    show(message(`Please read:\n${ENCRYPTED}`));
    const box = await screen.findByTestId("inline-pgp-decrypt");
    fireEvent.change(within(box).getByLabelText("Key passphrase"), { target: { value: "pw" } });
    await waitFor(() => expect((within(box).getByRole("button", { name: /Decrypt/ }) as HTMLButtonElement).disabled).toBe(false));
    fireEvent.click(within(box).getByRole("button", { name: /Decrypt/ }));
    expect(await screen.findByText("Secret words")).toBeTruthy();
    expect(crypto.decrypt).toHaveBeenCalledWith(expect.objectContaining({ privateKeyArmored: "PRIV", passphrase: "pw", armored: ENCRYPTED }));
    const block = screen.getByTestId("inline-pgp-block");
    expect(within(block).getByText(/Decrypted part \(not signed\)/)).toBeTruthy();
    expect(within(screen.getByTestId("inline-pgp-unprotected")).getByText(/Please read/)).toBeTruthy();
  });

  it("offers to decrypt attachments encrypted on their own, not public keys", async () => {
    const m = message("See the file.", [
      { id: "1", filename: "Bericht.pdf.pgp", content_type: "application/octet-stream", size: 9, content_id: null, inline: false },
      { id: "2", filename: "publickey - anna@example.com.asc", content_type: "application/pgp-keys", size: 9, content_id: null, inline: false },
    ] as MessageDetail["attachments"]);
    expect(inlinePgpSource(m)).toBeNull();
    expect(encryptedAttachments(m).map((a) => a.filename)).toEqual(["Bericht.pdf.pgp"]);
    crypto.decryptFile.mockResolvedValue({ filename: "Bericht.pdf", contentType: "application/pdf", data: new Uint8Array([1]), verified: "unsigned" });
    show(m);
    expect(screen.getByTestId("plain-body")).toBeTruthy();
    const box = await screen.findByTestId("inline-pgp-decrypt");
    expect(within(box).getByText("An attachment is PGP encrypted")).toBeTruthy();
    fireEvent.change(within(box).getByLabelText("Key passphrase"), { target: { value: "pw" } });
    await waitFor(() => expect((within(box).getByRole("button", { name: /Decrypt/ }) as HTMLButtonElement).disabled).toBe(false));
    fireEvent.click(within(box).getByRole("button", { name: /Decrypt/ }));
    expect(await screen.findByText("Bericht.pdf")).toBeTruthy();
    expect(crypto.decryptFile).toHaveBeenCalledWith(expect.objectContaining({ filename: "Bericht.pdf.pgp" }));
  });

  it("offers only attachments whose data is an encrypted message", async () => {
    crypto.files = {
      "2": SIG_BIN,
      "3": ascii("-----BEGIN PGP SIGNATURE-----\n\niQEz\n-----END PGP SIGNATURE-----\n"),
      "4": KEY_BIN,
      "5": ascii("-----BEGIN PGP MESSAGE-----\nComment: x\n\nwcBMA0\n-----END PGP MESSAGE-----\n"),
    };
    const m = message("Files.", [
      att("1", "report.pdf.pgp"),
      att("2", "report.pdf.gpg"),
      att("3", "release.tar.gz.asc", "text/plain"),
      att("4", "pubkey.gpg"),
      att("5", "notes.txt.asc", "text/plain"),
    ] as MessageDetail["attachments"]);
    crypto.decryptFile.mockImplementation(async ({ filename }: { filename: string }) => ({
      filename: filename.replace(/\.(pgp|asc)$/, ""), contentType: "text/plain", data: new Uint8Array([1]), verified: "unsigned",
    }));
    show(m);
    const box = await screen.findByTestId("inline-pgp-decrypt");
    expect(within(box).getByText("2 attachments are PGP encrypted")).toBeTruthy();
    await decryptWith("pw");
    expect(await screen.findByText("report.pdf")).toBeTruthy();
    expect(crypto.decryptFile.mock.calls.map((c) => c[0].filename)).toEqual(["report.pdf.pgp", "notes.txt.asc"]);
  });

  it("offers nothing for a release signature alone", async () => {
    crypto.files = { "1": ascii("-----BEGIN PGP SIGNATURE-----\n\niQEz\n-----END PGP SIGNATURE-----\n") };
    show(message("Release.", [att("1", "release.tar.gz.asc")] as MessageDetail["attachments"]));
    expect(screen.getByTestId("plain-body")).toBeTruthy();
    await new Promise((r) => setTimeout(r, 20));
    expect(screen.queryByTestId("inline-pgp-decrypt")).toBeNull();
  });

  it("keeps what decrypted when a file is not for this key", async () => {
    crypto.decrypt.mockResolvedValue({ text: "Secret words", verified: "unsigned" });
    crypto.decryptFile.mockImplementation(async ({ filename }: { filename: string }) => {
      if (filename === "for-eve.pdf.pgp") throw new Error("Session key decryption failed");
      return { filename: "mine.pdf", contentType: "application/pdf", data: new Uint8Array([1]), verified: "unsigned" };
    });
    show(message(`\n${ENCRYPTED}`, [att("1", "for-eve.pdf.pgp"), att("2", "mine.pdf.pgp")] as MessageDetail["attachments"]));
    await decryptWith("pw");
    expect(await screen.findByText("Secret words")).toBeTruthy();
    expect(screen.getByText("mine.pdf")).toBeTruthy();
    const failed = screen.getByTestId("inline-pgp-files-failed");
    expect(within(failed).getByText("for-eve.pdf.pgp")).toBeTruthy();
    expect(within(failed).getByText("could not be decrypted")).toBeTruthy();
    expect(screen.queryByTestId("inline-pgp-decrypt")).toBeNull();
  });

  it("keeps the other parts when one block is not for this key", async () => {
    const other = ENCRYPTED.replace("hIwD", "hIwE");
    crypto.decrypt.mockImplementation(async ({ armored }: { armored: string }) => {
      if (armored === other) throw new Error("Session key decryption failed");
      return { text: "Secret words", verified: "unsigned" };
    });
    show(message(`First:\n${ENCRYPTED}\nSecond:\n${other}`));
    await decryptWith("pw");
    expect(await screen.findByText("Secret words")).toBeTruthy();
    const blocks = screen.getAllByTestId("inline-pgp-block");
    expect(blocks).toHaveLength(2);
    expect(within(blocks[1]).getByTestId("inline-pgp-part-failed")).toBeTruthy();
    expect(within(blocks[1]).getByText(/could not be decrypted/)).toBeTruthy();
  });

  it("says the passphrase may be wrong when nothing decrypts", async () => {
    crypto.decrypt.mockRejectedValue(new Error("Incorrect key passphrase"));
    crypto.decryptFile.mockRejectedValue(new Error("Incorrect key passphrase"));
    show(message(`\n${ENCRYPTED}`, [att("1", "a.pdf.pgp")] as MessageDetail["attachments"]));
    const box = await decryptWith("wrong");
    expect(await within(box).findByRole("alert")).toBeTruthy();
    expect(screen.getByTestId("inline-pgp-decrypt")).toBeTruthy();
  });

  it("sums up files' statuses: Signed by only when every file is good", () => {
    expect(filesSummary([])).toBeNull();
    expect(filesSummary(["unsigned", "unsigned"])).toBeNull();
    expect(filesSummary(["valid", "valid"])).toEqual({ status: "valid", signed: 2, total: 2 });
    expect(filesSummary(["valid", "unsigned"])).toEqual({ status: "unsigned", signed: 1, total: 2 });
    expect(filesSummary(["valid", "no_key", "invalid"])).toEqual({ status: "invalid", signed: 1, total: 3 });
  });

  it("gives each decrypted file its own status, the text's status not covering them", async () => {
    crypto.decrypt.mockResolvedValue({ text: "Secret words", verified: "valid" });
    crypto.decryptFile.mockImplementation(async ({ filename }: { filename: string }) => ({
      filename: filename.replace(/\.pgp$/, ""),
      contentType: "application/pdf",
      data: new Uint8Array([1]),
      verified: filename === "signed.pdf.pgp" ? "valid" : "unsigned",
    }));
    show(message(`\n${ENCRYPTED}`, [att("1", "signed.pdf.pgp"), att("2", "loose.pdf.pgp")] as MessageDetail["attachments"]));
    await decryptWith("pw");
    expect(await screen.findByText("Secret words")).toBeTruthy();
    expect(screen.getByTestId("inline-pgp").getAttribute("data-layout")).toBe("whole");
    // The text's own status, then the text, then the files with theirs.
    const textStatus = screen.getByTestId("inline-pgp-status");
    expect(textStatus.getAttribute("data-status")).toBe("valid");
    const files = screen.getByTestId("inline-pgp-files");
    expect(textStatus.compareDocumentPosition(screen.getByTestId("inline-pgp-block")) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy();
    expect(screen.getByTestId("inline-pgp-block").compareDocumentPosition(files) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy();
    expect(within(files).getByText(/checked on its own/)).toBeTruthy();
    // Not every file is signed: no "Signed by" over them.
    const summary = within(files).getByTestId("inline-pgp-files-status");
    expect(summary.getAttribute("data-status")).toBe("unsigned");
    expect(summary.textContent).toContain("1 of 2 files have a valid signature");
    expect(summary.textContent).not.toContain("Signed by");
    const chips = within(files).getAllByTestId("pgp-file-status");
    expect(chips.map((c) => c.getAttribute("data-status"))).toEqual(["valid", "unsigned"]);
    expect(chips[0].closest("button")?.textContent).toContain("signed.pdf");
    expect(chips[1].closest("button")?.textContent).toContain("loose.pdf");
  });

  it("says Signed by over the files when every one is good", async () => {
    crypto.decryptFile.mockResolvedValue({ filename: "a.pdf", contentType: "application/pdf", data: new Uint8Array([1]), verified: "valid" });
    show(message("Files.", [att("1", "a.pdf.pgp")] as MessageDetail["attachments"]));
    await decryptWith("pw");
    const summary = await screen.findByTestId("inline-pgp-files-status");
    expect(summary.getAttribute("data-status")).toBe("valid");
    expect(summary.textContent).toContain("Signed by anna@example.com");
  });

  it("finds armor in an HTML-only body", () => {
    const m = { ...message(""), text: null, html: `<pre>${SIGNED.replace(/\n/g, "<br>")}</pre>` } as unknown as MessageDetail;
    expect(inlinePgpSource(m)).toContain("-----BEGIN PGP SIGNED MESSAGE-----\nHash: SHA512\n");
  });
});
