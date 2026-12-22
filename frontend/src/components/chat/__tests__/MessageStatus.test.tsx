import { render, screen } from "@testing-library/react";
import { describe, expect, it } from "vitest";
import { MessageStatus } from "../MessageStatus";

describe("outgoing message status", () => {
  it.each([
    ["sent", 0, 1, "Sent"],
    ["delivered", 1, 1, "Delivered"],
    ["read", 1, 1, "Read"],
    ["delivered", 1, null, "Delivered to some"],
    ["read", 2, null, "Read by some"],
    ["delivered", 2, 3, "Delivered to 2 of 3"],
    ["read", 1, 3, "Read by 1 of 3"],
    ["delivered", 3, 3, "Delivered to everyone"],
    ["read", 3, 3, "Read by everyone"],
  ] as const)("labels %s for %s of %s", (state, count, total, label) => {
    render(<MessageStatus status={{ state, delivered: count, read: state === "read" ? count : 0, total }} />);
    expect(screen.getByRole("img", { name: label }).title).toBe(label);
  });

  it("updates a pending message after a failed send", () => {
    const view = render(<MessageStatus status="sending" />);
    expect(screen.getByRole("img", { name: /sending/i })).toBeTruthy();
    view.rerender(<MessageStatus status="failed" />);
    expect(screen.getByRole("img", { name: "Not sent" })).toBeTruthy();
  });

  it("shows read in its own colour, delivered in the muted one", () => {
    render(<MessageStatus status={{ state: "read", delivered: 1, read: 1, total: 1 }} />);
    expect(screen.getByRole("img", { name: "Read" }).className).toMatch(/text-sky-/);
    render(<MessageStatus status={{ state: "delivered", delivered: 1, read: 0, total: 1 }} />);
    expect(screen.getByRole("img", { name: "Delivered" }).className).not.toMatch(/text-sky-/);
  });
});
