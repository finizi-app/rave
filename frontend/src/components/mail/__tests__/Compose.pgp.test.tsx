import { act, fireEvent, screen, waitFor } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { renderWithIntl } from "@/test/intl";
import { expectFocusTrapped, expectModalDialog, expectNoAxeViolations } from "@/test/dialog";

const PART = 'Content-Type: multipart/alternative; boundary="ALT"\r\n\r\n--ALT\r\n...';

const h = vi.hoisted(() => ({
  enqueue: vi.fn(),
  fetchPgpBody: vi.fn(),
  sign: vi.fn(),
  encrypt: vi.fn(),
  lookup: vi.fn(),
  inline: vi.fn(),
  keyForAddress: vi.fn(),
  identities: [] as { id: number; email: string }[],
  mobile: false,
  toast: Object.assign(vi.fn(), { success: vi.fn(), error: vi.fn(), info: vi.fn(), dismiss: vi.fn() }),
}));

vi.mock("sonner", () => ({ toast: h.toast }));
vi.mock("@/hooks/useCompose", () => {
  const m = () => ({ isPending: false, mutate: vi.fn(), mutateAsync: vi.fn() });
  return {
    useEnqueueOutbox: () => ({ isPending: false, mutate: h.enqueue }),
    useCancelOutbox: m,
    useSaveDraft: m,
    useUploadAttachment: m,
    useDeleteAttachment: m,
    useDeleteDraft: m,
    fetchPgpBody: h.fetchPgpBody,
  };
});
vi.mock("@/hooks/usePgp", () => ({
  usePgpKeys: () => ({ data: [{ id: 1, public_key: "MY-PUBLIC-KEY" }] }),
  useServerCapability: (name: string) => name === "pgp",
}));
vi.mock("@/lib/api", async (importOriginal) => ({
  ...(await importOriginal<typeof import("@/lib/api")>()),
  apiGet: vi.fn(async () => ({ private_key_enc: "MY-PRIVATE-KEY" })),
}));
vi.mock("@/lib/pgp/client", () => ({ signContent: h.sign, encryptMessage: h.encrypt, keyForAddress: h.keyForAddress }));
vi.mock("@/lib/pgp/lookup", () => ({ lookupPublicKey: h.lookup }));
vi.mock("@/lib/pgp/inlineSend", () => ({ buildInlinePgp: h.inline }));
vi.mock("@/hooks/useIdentities", () => ({ useIdentities: () => ({ data: h.identities }) }));
vi.mock("@/hooks/useDisplayPreferences", () => ({ useDisplayPreferences: () => ({ data: { undo_send_delay: 5 } }) }));
vi.mock("@/hooks/useIsMobile", () => ({ useIsMobile: () => h.mobile }));
vi.mock("@/hooks/useAutocomplete", () => ({ useAutocomplete: () => ({ results: [] }) }));
vi.mock("@tanstack/react-query", () => ({ useQueryClient: () => ({ setQueryData: vi.fn() }) }));
vi.mock("next/dynamic", () => ({ default: () => () => <div data-testid="rich-text-editor" /> }));

import { ComposeDialog } from "../ComposeDialog";
import { useComposeStore } from "@/stores/useComposeStore";
import { draftPgpValue, parseDraftPgp } from "@/lib/pgp/draftPgp";

async function flush() {
  for (let i = 0; i < 10; i++) {
    await act(async () => {
      await Promise.resolve();
    });
  }
}

async function sendWith(mode: "sign" | "encrypt", extra: Partial<ReturnType<typeof useComposeStore.getState>> = {}) {
  act(() => useComposeStore.getState().openCompose());
  renderWithIntl(<ComposeDialog />);
  act(() =>
    useComposeStore.setState({ to: "bob@example.com", subject: "Hello", body: "Some text", isHtml: false, pgpMode: mode, ...extra }),
  );
  fireEvent.click(screen.getByRole("button", { name: /^Send$/ }));
  fireEvent.change(screen.getByPlaceholderText("Key passphrase"), { target: { value: "secret" } });
  fireEvent.click(screen.getByRole("button", { name: mode === "sign" ? "Sign & Send" : "Encrypt & Send" }));
  // Done: queued, or the message open again after a failure.
  await waitFor(() => expect(h.enqueue.mock.calls.length + h.toast.error.mock.calls.length).toBeGreaterThan(0));
  await flush();
}

beforeEach(() => {
  for (const f of [h.enqueue, h.fetchPgpBody, h.sign, h.encrypt, h.toast.error]) f.mockReset();
  h.fetchPgpBody.mockResolvedValue({ part: PART });
  h.sign.mockResolvedValue({ signature: "SIGNATURE", micalg: "pgp-sha512" });
  h.encrypt.mockResolvedValue({ ciphertext: "CIPHERTEXT" });
  h.lookup.mockReset();
  h.lookup.mockResolvedValue({ key: "BOB-PUBLIC-KEY", source: "wkd" });
  h.toast.info.mockReset();
  h.identities = [];
  h.keyForAddress.mockReset();
  h.keyForAddress.mockResolvedValue(null);
  h.inline.mockReset();
  h.inline.mockImplementation(async (p: { mode: string }) => ({ mode: p.mode, inline: true, files: [], signature: null, ciphertext: null, micalg: "pgp-sha256", signed_part: null }));
});

afterEach(() => act(() => useComposeStore.getState().reset()));

describe("OpenPGP sends the whole body (text, HTML, attachments), as the server builds it", () => {
  it("signs the body the server gives and sends it with the signature", async () => {
    await sendWith("sign");
    expect(h.fetchPgpBody).toHaveBeenCalledWith(expect.objectContaining({ to: "bob@example.com", body: "Some text" }));
    expect(h.sign).toHaveBeenCalledWith({ privateKeyArmored: "MY-PRIVATE-KEY", passphrase: "secret", part: PART });
    expect(h.enqueue).toHaveBeenCalledTimes(1);
    expect(h.enqueue.mock.calls[0][0].pgp).toEqual({
      mode: "sign",
      signature: "SIGNATURE",
      ciphertext: null,
      micalg: "pgp-sha512",
      signed_part: PART,
      inline: false,
      files: [],
    });
  });

  it("encrypts that body for the recipients and the sender", async () => {
    await sendWith("encrypt");
    expect(h.encrypt).toHaveBeenCalledWith(
      expect.objectContaining({ content: PART, publicKeyArmoreds: ["MY-PUBLIC-KEY", "BOB-PUBLIC-KEY"] }),
    );
    expect(h.enqueue.mock.calls[0][0].pgp).toMatchObject({ mode: "encrypt", ciphertext: "CIPHERTEXT" });
    // A key from WKD (the address's own domain) is not announced.
    expect(h.toast.info).not.toHaveBeenCalled();
  });

  it("says when a recipient's key came from a key server", async () => {
    h.lookup.mockResolvedValue({ key: "BOB-SERVER-KEY", source: "keys.openpgp.org" });
    await sendWith("encrypt");
    expect(h.lookup).toHaveBeenCalledWith("bob@example.com");
    expect(h.encrypt).toHaveBeenLastCalledWith(
      expect.objectContaining({ publicKeyArmoreds: ["MY-PUBLIC-KEY", "BOB-SERVER-KEY"] }),
    );
    expect(h.toast.info).toHaveBeenCalledWith(
      "Encrypting to bob@example.com with the key found on keys.openpgp.org",
    );
  });

  it("encrypts to the user's own key for a recipient who is the user, without a note", async () => {
    h.lookup.mockResolvedValue({ key: "MY-OTHER-PUBLIC-KEY", source: "own" });
    await sendWith("encrypt");
    expect(h.encrypt).toHaveBeenLastCalledWith(
      expect.objectContaining({ publicKeyArmoreds: ["MY-PUBLIC-KEY", "MY-OTHER-PUBLIC-KEY"] }),
    );
    expect(h.toast.info).not.toHaveBeenCalled();
  });

  it("looks keys up by bare address, each once, not for addresses the user's key covers", async () => {
    h.identities = [{ id: 1, email: "alice@example.com" }, { id: 2, email: "support@example.com" }];
    // The key carries alice@example.com, not support@example.com.
    h.keyForAddress.mockImplementation(async ({ email }: { email: string }) => (email === "alice@example.com" ? "MY-PUBLIC-KEY" : null));
    h.lookup.mockImplementation(async (address: string) =>
      address === "support@example.com" ? { key: "SUPPORT-KEY", source: "own" } : address === "bob@example.com" ? { key: "BOB-PUBLIC-KEY", source: "wkd" } : null,
    );
    act(() => useComposeStore.getState().openCompose());
    renderWithIntl(<ComposeDialog />);
    act(() =>
      useComposeStore.setState({
        to: '"Svensson, Bob" <bob@example.com>, Alice <alice@example.com>',
        cc: "BOB@example.com, Support <support@example.com>, Carol <carol@example.com>",
        subject: "Hello", body: "Some text", isHtml: false, pgpMode: "encrypt",
      }),
    );
    fireEvent.click(screen.getByRole("button", { name: /^Send$/ }));
    fireEvent.change(screen.getByPlaceholderText("Key passphrase"), { target: { value: "secret" } });
    fireEvent.click(screen.getByRole("button", { name: "Encrypt & Send" }));
    await waitFor(() => expect(h.lookup).toHaveBeenCalledTimes(3));
    await flush();
    expect(h.lookup.mock.calls.map((c) => c[0]).sort()).toEqual(["bob@example.com", "carol@example.com", "support@example.com"]);
    // Carol has no key: the dialog names her as written.
    expect(await screen.findByText(/Carol <carol@example.com>/)).toBeTruthy();
  });

  it("a failure sends nothing, says why and opens the message again", async () => {
    h.sign.mockRejectedValue(new Error("Incorrect key passphrase"));
    await sendWith("sign");
    expect(h.enqueue).not.toHaveBeenCalled();
    expect(h.toast.error).toHaveBeenCalledWith("Incorrect key passphrase");
    expect(useComposeStore.getState().isOpen).toBe(true);
  });
});

describe("inline PGP, picked per message", () => {
  const attachments = [{ id: "a1", filename: "Bericht.pdf", contentType: "application/pdf", size: 3 }];

  it("signs the text as cleartext with each file and its .sig, not the MIME body", async () => {
    await sendWith("sign", { pgpInline: true, attachments, draftId: "d1" });
    expect(h.fetchPgpBody).not.toHaveBeenCalled();
    expect(h.inline).toHaveBeenCalledWith(
      expect.objectContaining({ mode: "sign", text: "Some text", files: attachments, privateKeyArmored: "MY-PRIVATE-KEY", passphrase: "secret" }),
    );
    expect(h.enqueue.mock.calls[0][0].pgp).toMatchObject({ mode: "sign", inline: true });
  });

  it("encrypts the text and each file for the recipients and the sender", async () => {
    await sendWith("encrypt", { pgpInline: true, attachments, draftId: "d1" });
    expect(h.fetchPgpBody).not.toHaveBeenCalled();
    expect(h.inline).toHaveBeenCalledWith(
      expect.objectContaining({ mode: "encrypt", publicKeyArmoreds: ["MY-PUBLIC-KEY", "BOB-PUBLIC-KEY"], files: attachments }),
    );
    expect(h.enqueue.mock.calls[0][0].pgp).toMatchObject({ mode: "encrypt", inline: true });
  });

  it("is a choice next to the PGP button, with a notice of what inline sends", () => {
    act(() => useComposeStore.getState().openCompose());
    renderWithIntl(<ComposeDialog />);
    expect(screen.queryByTestId("compose-pgp-format")).toBeNull();
    act(() => useComposeStore.setState({ to: "bob@example.com", body: "<p>Hi</p>", isHtml: true, pgpMode: "encrypt" }));
    const format = screen.getByTestId("compose-pgp-format");
    expect(format.textContent).toContain("PGP/MIME");
    expect(screen.queryByTestId("compose-pgp-inline-notice")).toBeNull();
    fireEvent.click(format);
    expect(useComposeStore.getState().pgpInline).toBe(true);
    expect(format.textContent).toContain("Inline");
    expect(screen.getByTestId("compose-pgp-inline-notice").textContent).toMatch(/encrypted \.pgp file.*Formatting is not kept/);
  });

  it("replies to inline PGP go inline, and a draft brings its choice back", () => {
    act(() => useComposeStore.getState().openReply({ to: "a@example.com", cc: "", subject: "Re: x", body: "", inReplyTo: null, references: null, pgpInline: true }));
    expect(useComposeStore.getState().pgpInline).toBe(true);
    act(() => useComposeStore.getState().openCompose());
    expect(useComposeStore.getState().pgpInline).toBe(false);
    act(() =>
      useComposeStore.getState().openDraft({
        id: "d", to: "", cc: "", bcc: "", subject: "", body: "", inReplyTo: null, references: null, attachments: [],
        pgp: { mode: "sign", inline: true },
      }),
    );
    expect(useComposeStore.getState()).toMatchObject({ pgpMode: "sign", pgpInline: true });
  });

  it("writes and reads the draft's X-Rave-Pgp value", () => {
    expect(draftPgpValue("encrypt", true)).toBe("encrypt inline");
    expect(draftPgpValue("sign", false)).toBe("sign");
    expect(draftPgpValue("off", true)).toBeNull();
    expect(parseDraftPgp("encrypt inline")).toEqual({ mode: "encrypt", inline: true });
    expect(parseDraftPgp(" Sign ")).toEqual({ mode: "sign", inline: false });
    expect(parseDraftPgp("seal")).toBeNull();
    expect(parseDraftPgp(null)).toBeNull();
  });
});

describe("the OpenPGP questions are dialogs stacked over compose", () => {
  function openCompose(mode: "sign" | "encrypt") {
    act(() => useComposeStore.getState().openCompose());
    renderWithIntl(<ComposeDialog />);
    act(() =>
      useComposeStore.setState({ to: "bob@example.com", subject: "Hello", body: "Some text", isHtml: false, pgpMode: mode }),
    );
  }

  afterEach(() => {
    h.mobile = false;
  });

  it.each([
    ["desktop (compose a window)", false],
    ["phone (compose modal itself)", true],
  ])("the passphrase on the %s: a modal dialog with focus in its field; Escape closes it, not compose", async (_, mobile) => {
    h.mobile = mobile;
    openCompose("sign");
    fireEvent.click(screen.getByRole("button", { name: /^Send$/ }));
    const dialog = await screen.findByRole("dialog", { name: "Sign message" });
    await waitFor(() => expect(document.activeElement).toBe(screen.getByLabelText("Key passphrase")));
    expectModalDialog(dialog, { name: "Sign message" });
    expectFocusTrapped(dialog);
    await expectNoAxeViolations(dialog);
    await act(async () => {
      fireEvent.keyDown(document.activeElement!, { key: "Escape" });
    });
    await waitFor(() => expect(dialog.isConnected).toBe(false));
    expect(useComposeStore.getState().isOpen).toBe(true);
    expect(screen.getByTestId("compose-dialog-content-transition")).toBeTruthy();
    expect(h.enqueue).not.toHaveBeenCalled();
  });

  it("recipients without a key: an alertdialog that lists them and starts on Cancel", async () => {
    h.lookup.mockResolvedValue(null);
    openCompose("encrypt");
    fireEvent.click(screen.getByRole("button", { name: /^Send$/ }));
    fireEvent.change(screen.getByLabelText("Key passphrase"), { target: { value: "secret" } });
    fireEvent.click(screen.getByRole("button", { name: "Encrypt & Send" }));
    const alert = await screen.findByRole("alertdialog");
    expectModalDialog(alert, { name: /key/i, role: "alertdialog" });
    expect(alert.textContent).toContain("bob@example.com");
    await waitFor(() => expect(document.activeElement?.textContent).toBe("Cancel"));
    await expectNoAxeViolations(alert);
    await act(async () => {
      fireEvent.keyDown(document.activeElement!, { key: "Escape" });
    });
    await waitFor(() => expect(alert.isConnected).toBe(false));
    expect(h.encrypt).not.toHaveBeenCalled();
    expect(useComposeStore.getState().isOpen).toBe(true);
  });
});
