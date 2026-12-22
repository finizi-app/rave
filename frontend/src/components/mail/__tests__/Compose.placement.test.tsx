import { act, fireEvent, screen } from "@testing-library/react";
import { afterEach, beforeAll, beforeEach, describe, expect, it, vi } from "vitest";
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
vi.mock("@/hooks/useIsMobile", () => ({ useIsMobile: () => false }));
vi.mock("@/hooks/useAutocomplete", () => ({ useAutocomplete: () => ({ results: [] }) }));
vi.mock("@tanstack/react-query", () => ({ useQueryClient: () => ({ setQueryData: vi.fn() }) }));
vi.mock("next/dynamic", () => ({ default: () => () => <div data-testid="rich-text-editor" /> }));

import { ComposeDialog } from "../ComposeDialog";
import { useComposeStore } from "@/stores/useComposeStore";
import { getComposePlacement, setComposeAnchor, setComposePlacement } from "@/lib/composePlacement";

const win = () => screen.getByTestId("compose-dialog-content-transition");

let anchor: HTMLElement;

beforeAll(() => {
  globalThis.ResizeObserver ??= class {
    observe() {}
    unobserve() {}
    disconnect() {}
  } as unknown as typeof ResizeObserver;
});

beforeEach(() => {
  localStorage.clear();
  anchor = document.createElement("section");
  anchor.getBoundingClientRect = () => ({ left: 500, top: 40, width: 700, height: 800 }) as DOMRect;
  document.body.appendChild(anchor);
});

afterEach(() => {
  act(() => useComposeStore.getState().reset());
  act(() => setComposeAnchor(null));
  anchor.remove();
});

function open() {
  act(() => useComposeStore.getState().openCompose());
  renderWithIntl(<ComposeDialog />);
}

describe("the Compose in preference", () => {
  it("defaults to a window and is stored per device", () => {
    expect(getComposePlacement()).toBe("window");
    setComposePlacement("pane");
    expect(getComposePlacement()).toBe("pane");
    setComposePlacement("window");
    expect(localStorage.getItem("rave:compose-in")).toBeNull();
  });

  it("opens as a window by default", () => {
    act(() => setComposeAnchor(anchor));
    open();
    expect(win().dataset.placement).toBe("window");
  });

  it("opens in full view", () => {
    setComposePlacement("full");
    open();
    expect(win().dataset.placement).toBe("full");
  });

  it("opens over the reading pane, at its place, and pops out to a window", () => {
    setComposePlacement("pane");
    act(() => setComposeAnchor(anchor));
    open();
    expect(win().dataset.placement).toBe("pane");
    expect(win().style.left).toBe("500px");
    expect(win().style.width).toBe("700px");
    fireEvent.click(screen.getByTestId("compose-pop-out"));
    expect(win().dataset.placement).toBe("window");
    fireEvent.click(screen.getByTestId("compose-dock"));
    expect(win().dataset.placement).toBe("pane");
    fireEvent.click(screen.getByTestId("compose-maximize"));
    expect(win().dataset.placement).toBe("full");
  });

  it("is a window when no reading pane is on screen, and offers no docking", () => {
    setComposePlacement("pane");
    open();
    expect(win().dataset.placement).toBe("window");
    expect(screen.queryByTestId("compose-dock")).toBeNull();
  });
});
