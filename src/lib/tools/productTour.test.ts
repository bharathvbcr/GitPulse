import { describe, expect, it } from "vitest";
import { get } from "svelte/store";
import { createProductTour, TOUR_STEPS } from "./productTour";

function fixture(raw: string | null = null) {
  let saved = raw;
  const storage = { getItem: () => saved, setItem: (_key: string, value: string) => { saved = value; } };
  return { storage, tour: createProductTour(() => storage), readSaved: () => saved };
}

describe("product walkthrough lifecycle", () => {
  it("defines the 9 walkthrough steps in chapter order", () => {
    expect(TOUR_STEPS).toEqual([
      "welcome",
      "repository",
      "views",
      "workspace",
      "tasks",
      "agents-setup",
      "permissions",
      "tips",
      "ready",
    ]);
  });

  it("opens on first launch and resumes the saved step", () => {
    const { tour, storage } = fixture();
    tour.initialize();
    expect(get(tour).open).toBe(true);
    tour.next();
    const resumed = createProductTour(() => storage);
    resumed.initialize();
    expect(get(resumed).step).toBe(1);
  });

  it("persists Later without claiming completion and reopens at that step", () => {
    const { tour, storage } = fixture();
    tour.initialize(); tour.next(); tour.dismiss();
    const resumed = createProductTour(() => storage);
    resumed.initialize();
    expect(get(resumed).open).toBe(false);
    expect(get(resumed).status).toBe("deferred");
    resumed.open();
    expect(get(resumed).step).toBe(1);
  });

  it("persists manual resume so a reload keeps the active tour open", () => {
    const { tour, storage } = fixture();
    tour.initialize(); tour.next(); tour.dismiss(); tour.open();
    const resumed = createProductTour(() => storage);
    resumed.initialize();
    expect(get(resumed).open).toBe(true);
    expect(get(resumed).step).toBe(1);
  });

  it("bounds navigation, completes only at the end, and replays from the start", () => {
    const { tour, storage } = fixture();
    tour.initialize(); tour.back();
    expect(get(tour).step).toBe(0);
    expect(tour.finish()).toBe(false);
    for (let i = 0; i < 50; i++) tour.next();
    expect(get(tour).step).toBe(TOUR_STEPS.length - 1);
    expect(tour.finish()).toBe(true);
    const resumed = createProductTour(() => storage);
    resumed.initialize();
    expect(get(resumed).open).toBe(false);
    resumed.open();
    expect(get(resumed).step).toBe(0);
  });

  it("jumps via goTo with clamping and persists the active step", () => {
    const { tour, storage, readSaved } = fixture();
    tour.initialize();
    tour.goTo(4);
    expect(get(tour).step).toBe(4);
    expect(JSON.parse(readSaved() ?? "{}")).toEqual({ version: 1, step: 4, status: "active" });

    tour.goTo(-3);
    expect(get(tour).step).toBe(0);

    tour.goTo(999);
    expect(get(tour).step).toBe(TOUR_STEPS.length - 1);

    tour.goTo(Number.NaN);
    expect(get(tour).step).toBe(TOUR_STEPS.length - 1);

    const resumed = createProductTour(() => storage);
    resumed.initialize();
    expect(get(resumed).step).toBe(TOUR_STEPS.length - 1);
  });

  it("ignores goTo while the tour is closed", () => {
    const { tour } = fixture();
    tour.initialize();
    tour.dismiss();
    tour.goTo(3);
    expect(get(tour).open).toBe(false);
    expect(get(tour).step).toBe(0);
  });

  it.each(['null', '{}', '{', '{"version":2}', '{"version":1,"step":-1,"status":"active"}', '{"version":1,"step":99,"status":"active"}', '{"version":1,"step":0.5,"status":"active"}', '{"version":1,"step":0,"status":"granted"}'])("recovers invalid data: %s", raw => {
    const { tour } = fixture(raw);
    tour.initialize();
    expect(get(tour).open).toBe(true);
    expect(get(tour).step).toBe(0);
  });

  it("reports unavailable storage and allows an explicit session-only exit", () => {
    const tour = createProductTour(() => { throw new Error("denied"); });
    tour.initialize();
    expect(get(tour).error).toContain("couldn't be loaded");
    expect(tour.dismiss()).toBe(false);
    expect(get(tour).open).toBe(true);
    expect(get(tour).error).toContain("couldn't be saved");
    tour.closeForSession();
    expect(get(tour).open).toBe(false);
  });

  it("does not claim saved completion on quota failure and can retry", () => {
    let fail = true;
    const tour = createProductTour(() => ({ getItem: () => null, setItem: () => { if (fail) throw new Error("quota"); } }));
    tour.initialize();
    for (let i = 1; i < TOUR_STEPS.length; i++) tour.next();
    expect(tour.finish()).toBe(false);
    expect(get(tour).status).toBe("active");
    fail = false;
    expect(tour.finish()).toBe(true);
    expect(get(tour).error).toBe(null);
  });

  it("initializes once and ignores navigation while closed", () => {
    const { tour } = fixture();
    tour.initialize(); tour.dismiss(); tour.initialize(); tour.next(); tour.back();
    expect(get(tour).open).toBe(false);
    expect(get(tour).step).toBe(0);
    expect(tour.finish()).toBe(false);
  });

  it("defers auto-open on first run when deferForExternalOpen runs before initialize", () => {
    let getCalls = 0;
    let saved: string | null = null;
    const tour = createProductTour(() => ({
      getItem: () => { getCalls += 1; return saved; },
      setItem: (_key: string, value: string) => { saved = value; },
    }));
    tour.deferForExternalOpen();
    tour.initialize();
    expect(getCalls).toBe(1);
    expect(get(tour).open).toBe(false);
    expect(get(tour).step).toBe(0);
    expect(get(tour).status).toBe("active");
    expect(saved).toBe(null);
    // Subsequent initialize() is a no-op and does not reopen the deferred modal.
    tour.initialize();
    expect(getCalls).toBe(1);
    expect(get(tour).open).toBe(false);
  });

  it("keeps saved active live chapters open when deferForExternalOpen runs before initialize", () => {
    const raw = JSON.stringify({ version: 1, step: 2, status: "active" });
    const { tour, readSaved } = fixture(raw);
    tour.deferForExternalOpen();
    tour.initialize();
    expect(get(tour).open).toBe(true);
    expect(get(tour).step).toBe(2);
    expect(get(tour).status).toBe("active");
    expect(readSaved()).toBe(raw);
  });

  it("defers auto-open on storage errors when deferForExternalOpen runs before initialize without writing storage", () => {
    let setCalls = 0;
    const tour = createProductTour(() => ({
      getItem: () => { throw new Error("denied"); },
      setItem: () => { setCalls += 1; throw new Error("quota"); },
    }));
    tour.deferForExternalOpen();
    tour.initialize();
    expect(get(tour).open).toBe(false);
    expect(get(tour).error).toContain("couldn't be loaded");
    expect(setCalls).toBe(0);
  });

  it("allows manual open after deferForExternalOpen before initialize", () => {
    const { tour, readSaved } = fixture();
    tour.deferForExternalOpen();
    tour.initialize();
    expect(get(tour).open).toBe(false);
    tour.open();
    expect(get(tour).open).toBe(true);
    expect(get(tour).step).toBe(0);
    expect(JSON.parse(readSaved() ?? "{}")).toEqual({ version: 1, step: 0, status: "active" });
  });

  it("resumes saved progress when manual open runs before initialize", () => {
    const raw = JSON.stringify({ version: 1, step: 3, status: "deferred" });
    const { tour, readSaved } = fixture(raw);
    tour.open();
    expect(get(tour).open).toBe(true);
    expect(get(tour).step).toBe(3);
    expect(get(tour).status).toBe("active");
    expect(JSON.parse(readSaved() ?? "{}")).toEqual({ version: 1, step: 3, status: "active" });
  });

  it("closes step 0 without modifying storage when deferForExternalOpen runs after initialize", () => {
    const { tour, readSaved } = fixture();
    tour.initialize();
    expect(get(tour).open).toBe(true);
    expect(get(tour).step).toBe(0);
    tour.deferForExternalOpen();
    expect(get(tour).open).toBe(false);
    expect(get(tour).status).toBe("active");
    expect(readSaved()).toBe(null);
  });

  it("keeps live chapters open when deferForExternalOpen runs after initialize", () => {
    const { tour, readSaved } = fixture();
    tour.initialize();
    tour.next();
    expect(get(tour).open).toBe(true);
    expect(get(tour).step).toBe(1);
    const savedBefore = readSaved();
    tour.deferForExternalOpen();
    expect(get(tour).open).toBe(true);
    expect(get(tour).step).toBe(1);
    expect(readSaved()).toBe(savedBefore);
  });
});
