import { act, fireEvent, screen } from "@testing-library/react";
import { afterEach, beforeAll, describe, expect, it, vi } from "vitest";
import { renderWithIntl } from "@/test/intl";

vi.mock("sonner", () => ({ toast: Object.assign(vi.fn(), { success: vi.fn(), error: vi.fn(), info: vi.fn(), dismiss: vi.fn() }) }));
vi.mock("@/hooks/useCompose", () => {
  const m = () => ({ isPending: false, mutate: vi.fn(), mutateAsync: vi.fn() });
  return {
    useEnqueueOutbox: m,
    useCancelOutbox: m,
    useSaveDraft: m,
    useUploadAttachment: m,
    useDeleteAttachment: m,
    useDeleteDraft: m,
  };
});
vi.mock("@/hooks/usePgp", () => ({ usePgpKeys: () => ({ data: null }), useServerCapability: () => false }));
vi.mock("@/hooks/useIdentities", () => ({ useIdentities: () => ({ data: [] }) }));
vi.mock("@/hooks/useDisplayPreferences", () => ({ useDisplayPreferences: () => ({ data: { undo_send_delay: 5 } }) }));
vi.mock("@/hooks/useIsMobile", () => ({ useIsMobile: () => true }));
vi.mock("@/hooks/useAutocomplete", () => ({ useAutocomplete: () => ({ results: [] }) }));
vi.mock("@tanstack/react-query", () => ({ useQueryClient: () => ({ setQueryData: vi.fn() }) }));
vi.mock("next/dynamic", () => ({ default: () => () => <div data-testid="rich-text-editor" /> }));

import { ComposeDialog } from "../ComposeDialog";
import { useComposeStore } from "@/stores/useComposeStore";

const win = () => screen.getByTestId("compose-dialog-content-transition");

beforeAll(() => {
  globalThis.ResizeObserver ??= class {
    observe() {}
    unobserve() {}
    disconnect() {}
  } as unknown as typeof ResizeObserver;
});

afterEach(() => {
  act(() => useComposeStore.getState().reset());
});

function open() {
  act(() => useComposeStore.getState().openCompose());
  renderWithIntl(<ComposeDialog />);
}

describe("compose on a phone with the keyboard up (#104)", () => {
  it("opens as the half-height sheet and goes full screen when a field takes focus", () => {
    open();
    expect(win().dataset.placement).toBe("sheet");
    const subject = win().querySelectorAll<HTMLInputElement>('input[type="text"]');
    act(() => {
      subject[subject.length - 1].focus();
    });
    expect(win().dataset.placement).toBe("full");
  });

  it("stays a sheet when a button takes focus", () => {
    open();
    const button = win().querySelector<HTMLButtonElement>("button")!;
    act(() => {
      button.focus();
    });
    expect(win().dataset.placement).toBe("sheet");
  });

  it("can be collapsed to a sheet again after it went full screen", () => {
    open();
    const subject = win().querySelectorAll<HTMLInputElement>('input[type="text"]');
    act(() => {
      subject[subject.length - 1].focus();
    });
    fireEvent.click(screen.getByTitle("Collapse"));
    expect(win().dataset.placement).toBe("sheet");
  });
});
