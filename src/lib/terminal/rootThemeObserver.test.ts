import { afterEach, describe, expect, it, vi } from "vitest";
import { subscribeRootThemeMutation } from "./rootThemeObserver";

class FakeMutationObserver {
  static instances: FakeMutationObserver[] = [];
  observed: Array<{ target: Node; options?: MutationObserverInit }> = [];
  disconnected = 0;
  readonly callback: MutationCallback;

  constructor(callback: MutationCallback) {
    this.callback = callback;
    FakeMutationObserver.instances.push(this);
  }

  observe(target: Node, options?: MutationObserverInit): void {
    this.observed.push({ target, options });
  }

  disconnect(): void {
    this.disconnected += 1;
  }

  takeRecords(): MutationRecord[] {
    return [];
  }

  trigger(): void {
    this.callback([], this as unknown as MutationObserver);
  }
}

describe("subscribeRootThemeMutation", () => {
  afterEach(() => {
    FakeMutationObserver.instances = [];
    vi.unstubAllGlobals();
  });

  function installDom() {
    const documentElement = { nodeName: "HTML" } as unknown as HTMLElement;
    vi.stubGlobal("document", { documentElement });
    vi.stubGlobal("MutationObserver", FakeMutationObserver);
    return { documentElement };
  }

  it("shares one MutationObserver across multiple subscribers and disconnects when the last leaves", () => {
    const { documentElement } = installDom();
    let a = 0;
    let b = 0;

    const unsubA = subscribeRootThemeMutation(() => { a += 1; });
    const unsubB = subscribeRootThemeMutation(() => { b += 1; });

    expect(FakeMutationObserver.instances).toHaveLength(1);
    const observer = FakeMutationObserver.instances[0]!;
    expect(observer.observed).toEqual([
      { target: documentElement, options: { attributes: true, attributeFilter: ["class", "style"] } },
    ]);

    observer.trigger();
    expect(a).toBe(1);
    expect(b).toBe(1);

    unsubA();
    unsubA();
    expect(observer.disconnected).toBe(0);

    observer.trigger();
    expect(a).toBe(1);
    expect(b).toBe(2);

    unsubB();
    expect(observer.disconnected).toBe(1);

    // Re-subscribing after teardown creates a fresh observer.
    const unsubC = subscribeRootThemeMutation(() => { a += 10; });
    expect(FakeMutationObserver.instances).toHaveLength(2);
    FakeMutationObserver.instances[1]!.trigger();
    expect(a).toBe(11);
    unsubC();
    expect(FakeMutationObserver.instances[1]!.disconnected).toBe(1);
  });

  it("isolates throwing and self-unsubscribing callbacks during fanout", () => {
    installDom();
    let selfCalls = 0;
    let siblingCalls = 0;
    let unsubSelf = () => {};

    const unsubThrow = subscribeRootThemeMutation(() => {
      throw new Error("theme failure");
    });
    unsubSelf = subscribeRootThemeMutation(() => {
      selfCalls += 1;
      unsubSelf();
    });
    const unsubSibling = subscribeRootThemeMutation(() => {
      siblingCalls += 1;
    });

    const observer = FakeMutationObserver.instances[0]!;
    expect(() => observer.trigger()).not.toThrow();
    expect(selfCalls).toBe(1);
    expect(siblingCalls).toBe(1);

    observer.trigger();
    expect(selfCalls).toBe(1);
    expect(siblingCalls).toBe(2);

    unsubThrow();
    unsubSibling();
    expect(observer.disconnected).toBe(1);
  });

  it("is a no-op when document or MutationObserver is unavailable", () => {
    vi.stubGlobal("document", undefined);
    const unsub = subscribeRootThemeMutation(() => {});
    expect(() => unsub()).not.toThrow();
    expect(FakeMutationObserver.instances).toHaveLength(0);
  });
});
