// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { describe, expect, it } from "vitest";
import {
  registerApprovalNotificationPresentation,
  type ApprovalNotificationsModule,
} from "../src/notifications/approvalPresentation";
import {
  ACTION_DENY_AND_INTERRUPT_ID,
  ACTION_DENY_ID,
  NOTIFICATION_CATEGORIES,
} from "../plugins/with-nse";

type Handler = Parameters<NonNullable<ApprovalNotificationsModule["setNotificationHandler"]>>[0];

function fakeNotifications() {
  const registrations: { id: string; actions: string[]; settle: (ok: boolean) => void }[] = [];
  let handler: Handler = null;
  const module: ApprovalNotificationsModule = {
    setNotificationCategoryAsync: (id, actions) =>
      new Promise((resolve, reject) => {
        registrations.push({
          id,
          actions: actions.map((a) => a.identifier),
          settle: (ok) => (ok ? resolve(undefined) : reject(new Error("native refused"))),
        });
      }),
    setNotificationHandler: (h) => {
      handler = h;
    },
  };
  return { module, registrations, handler: () => handler };
}

const settled = async (p: Promise<unknown>): Promise<boolean> => {
  let done = false;
  void p.then(() => {
    done = true;
  });
  await new Promise((r) => setTimeout(r, 10));
  return done;
};

describe("approval notification presentation waits for the Deny categories", () => {
  it("registers only Deny and Deny & Stop, and holds a foreground alert until they are registered", async () => {
    const n = fakeNotifications();
    const registered = registerApprovalNotificationPresentation(n.module, NOTIFICATION_CATEGORIES);

    expect(n.registrations.map((r) => r.actions)).toEqual([[ACTION_DENY_ID, ACTION_DENY_AND_INTERRUPT_ID]]);
    const handler = n.handler();
    expect(handler).not.toBeNull();

    // An alert arriving now must not be answered while the registration is pending.
    const presentation = handler!.handleNotification();
    expect(await settled(presentation)).toBe(false);

    n.registrations[0]!.settle(true);
    expect(await registered).toBe(true);
    expect(await presentation).toEqual({
      shouldShowBanner: true,
      shouldShowList: true,
      shouldPlaySound: true,
      shouldSetBadge: true,
    });
  });

  it("still presents the alert, and reports false, when a registration fails", async () => {
    const n = fakeNotifications();
    const registered = registerApprovalNotificationPresentation(n.module, NOTIFICATION_CATEGORIES);
    const presentation = n.handler()!.handleNotification();
    n.registrations[0]!.settle(false);
    expect(await registered).toBe(false);
    expect((await presentation).shouldShowBanner).toBe(true);
  });

  it("refuses an Approve action before any registration or handler is installed", () => {
    const n = fakeNotifications();
    expect(() =>
      registerApprovalNotificationPresentation(n.module, [
        {
          identifier: "approval",
          allowApproveOnLockScreen: false,
          actions: [
            {
              identifier: "approve",
              buttonTitle: "Approve",
              options: { opensAppToForeground: false, isDestructive: false, isAuthenticationRequired: true },
            },
          ],
        },
      ] as unknown as typeof NOTIFICATION_CATEGORIES),
    ).toThrow();
    expect(n.registrations).toHaveLength(0);
    expect(n.handler()).toBeNull();
  });
});
