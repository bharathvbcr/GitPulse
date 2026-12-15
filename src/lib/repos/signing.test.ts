import { describe, expect, it } from "vitest";
import {
  keysForFormat,
  nextSignMode,
  signingFormatLabel,
  signModeLabel,
  signModeTooltip,
  type SigningKeyInventory,
} from "./signing";

describe("SignMode helpers", () => {
  it("cycles cleanly through default -> sign -> no_sign -> default", () => {
    expect(nextSignMode("default")).toBe("sign");
    expect(nextSignMode("sign")).toBe("no_sign");
    expect(nextSignMode("no_sign")).toBe("default");
  });

  it("provides distinct labels and tooltips for every SignMode", () => {
    const modes = ["default", "sign", "no_sign"] as const;
    const labels = new Set(modes.map(signModeLabel));
    const tooltips = new Set(modes.map(signModeTooltip));
    expect(labels.size).toBe(3);
    expect(tooltips.size).toBe(3);
  });
});

describe("signingFormatLabel", () => {
  it("maps formats to readable labels", () => {
    expect(signingFormatLabel("openpgp")).toBe("GPG");
    expect(signingFormatLabel("ssh")).toBe("SSH");
    expect(signingFormatLabel("x509")).toBe("X.509");
  });
});

describe("keysForFormat", () => {
  const inventory: SigningKeyInventory = {
    keys: [
      {
        format: "openpgp",
        key_id: "0123456789ABCDEF",
        label: "Alice <alice@example.com>",
        detail: "0123456789ABCDEF",
        source: "gpg",
      },
      {
        format: "ssh",
        key_id: "/home/alice/.ssh/id_ed25519.pub",
        label: "id_ed25519.pub",
        detail: "ssh-ed25519",
        source: "ssh-file",
      },
    ],
    gpg_available: true,
    ssh_keygen_available: true,
    warnings: [],
  };

  it("filters discovered keys by signing format", () => {
    expect(keysForFormat(null, "openpgp")).toEqual([]);
    expect(keysForFormat(inventory, "openpgp").map((k) => k.key_id)).toEqual([
      "0123456789ABCDEF",
    ]);
    expect(keysForFormat(inventory, "ssh").map((k) => k.key_id)).toEqual([
      "/home/alice/.ssh/id_ed25519.pub",
    ]);
  });
});
