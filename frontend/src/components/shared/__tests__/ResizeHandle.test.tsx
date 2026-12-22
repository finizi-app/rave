import { fireEvent, screen } from "@testing-library/react";
import { describe, expect, it, vi } from "vitest";
import { renderWithIntl } from "@/test/intl";
import { ResizeHandle } from "../ResizeHandle";

describe("resize handle", () => {
  it("widens the panel to its left with the right arrow", () => {
    const setSize = vi.fn();
    renderWithIntl(<ResizeHandle getSize={() => 300} setSize={setSize} />);
    fireEvent.keyDown(screen.getByRole("button"), { key: "ArrowRight" });
    expect(setSize).toHaveBeenLastCalledWith(316);
  });

  it("reversed, widens the panel to its right with the left arrow (the thread panel)", () => {
    const setSize = vi.fn();
    renderWithIntl(<ResizeHandle reverse getSize={() => 380} setSize={setSize} />);
    const handle = screen.getByRole("button");
    fireEvent.keyDown(handle, { key: "ArrowLeft" });
    expect(setSize).toHaveBeenLastCalledWith(396);
    fireEvent.keyDown(handle, { key: "ArrowRight", shiftKey: true });
    expect(setSize).toHaveBeenLastCalledWith(316);
  });
});
