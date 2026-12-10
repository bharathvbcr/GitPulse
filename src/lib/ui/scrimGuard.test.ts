import { describe, expect, it, vi } from "vitest";
import { createScrimGuard } from "./scrimGuard";

describe("createScrimGuard", () => {
  const scrim = { id: "scrim" };
  const card = { id: "card" };

  it("closes when pointerdown and click both land on the scrim", () => {
    const onClose = vi.fn();
    const guard = createScrimGuard(onClose);

    guard.onpointerdown({ target: scrim, currentTarget: scrim });
    guard.onclick({ target: scrim, currentTarget: scrim });

    expect(onClose).toHaveBeenCalledTimes(1);
  });

  it("ignores a drag-out that starts inside the card and ends on the scrim", () => {
    const onClose = vi.fn();
    const guard = createScrimGuard(onClose);

    guard.onpointerdown({ target: card, currentTarget: scrim });
    guard.onclick({ target: scrim, currentTarget: scrim });

    expect(onClose).not.toHaveBeenCalled();
  });

  it("ignores a drag-in that starts on the scrim and ends inside the card", () => {
    const onClose = vi.fn();
    const guard = createScrimGuard(onClose);

    guard.onpointerdown({ target: scrim, currentTarget: scrim });
    guard.onclick({ target: card, currentTarget: scrim });

    expect(onClose).not.toHaveBeenCalled();
  });

  it("ignores a click without a preceding scrim pointerdown and resets after click", () => {
    const onClose = vi.fn();
    const guard = createScrimGuard(onClose);

    guard.onclick({ target: scrim, currentTarget: scrim });
    expect(onClose).not.toHaveBeenCalled();

    guard.onpointerdown({ target: scrim, currentTarget: scrim });
    guard.onclick({ target: scrim, currentTarget: scrim });
    guard.onclick({ target: scrim, currentTarget: scrim });
    expect(onClose).toHaveBeenCalledTimes(1);
  });
});
