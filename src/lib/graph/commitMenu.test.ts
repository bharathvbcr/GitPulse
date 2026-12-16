import { describe, expect, it } from "vitest";
import { commitActions, ITEMS } from "./commitMenu";

describe("commitMenu", () => {
  it("includes create-tag in commitActions and ITEMS", () => {
    const actions = commitActions();
    expect(actions).toEqual(ITEMS);
    const createTag = actions.find((item) => item.id === "create-tag");
    expect(createTag).toBeDefined();
    expect(createTag?.label).toBe("Create tag here…");
    expect(createTag?.section).toBe("mutate");
  });
});
