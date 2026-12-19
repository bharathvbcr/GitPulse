// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { assertNoLockScreenApproveActions, type NotificationCategorySpec } from "../../plugins/with-nse";

/** The slice of expo-notifications that approval presentation uses. */
export interface ApprovalNotificationsModule {
  setNotificationCategoryAsync?: (
    id: string,
    actions: ReadonlyArray<{
      identifier: string;
      buttonTitle: string;
      options: {
        opensAppToForeground: boolean;
        isDestructive: boolean;
        isAuthenticationRequired: boolean;
      };
    }>,
  ) => Promise<unknown>;
  setNotificationHandler?: (
    handler: {
      handleNotification: () => Promise<{
        shouldShowBanner: boolean;
        shouldShowList: boolean;
        shouldPlaySound: boolean;
        shouldSetBadge: boolean;
      }>;
    } | null,
  ) => void;
}

/**
 * Registers the Deny-only notification categories and holds every foreground
 * presentation until that registration has settled, so an approval that arrives
 * while the app starts is never drawn before its Deny actions exist.
 *
 * The handler is installed in the same synchronous tick as the registration calls, so no
 * notification can be handled between the two. expo-notifications
 * waits 3 seconds for a handler's answer and then presents the notification with its
 * default behavior, so a registration that hangs delays an alert by at most that long.
 * A registration that fails still lets the alert show (without the buttons): a dropped
 * approval prompt is worse, and tapping the alert opens the app's own approval sheet.
 * The returned promise resolves to whether every category registered.
 */
export function registerApprovalNotificationPresentation(
  notifications: ApprovalNotificationsModule,
  categories: readonly NotificationCategorySpec[],
): Promise<boolean> {
  assertNoLockScreenApproveActions(categories);

  const registered = Promise.all(
    categories.map((category) =>
      notifications.setNotificationCategoryAsync?.(
        category.identifier,
        category.actions.map((a) => ({
          identifier: a.identifier,
          buttonTitle: a.buttonTitle,
          options: { ...a.options },
        })),
      ),
    ),
  ).then(
    () => true,
    () => false,
  );

  // Same presentation as expo-notifications' own default, after registration settles.
  notifications.setNotificationHandler?.({
    handleNotification: async () => {
      await registered;
      return { shouldShowBanner: true, shouldShowList: true, shouldPlaySound: true, shouldSetBadge: true };
    },
  });

  return registered;
}
