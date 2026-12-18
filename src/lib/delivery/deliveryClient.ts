import { invoke } from "../ipc/invoke";
import type {
  DeliveryActorFilter,
  DeliveryWindowDays,
  LocalDeliveryReport,
  PrHistorySyncResult,
} from "./types";

export const deliveryApi = {
  report: async (
    repoPaths: string[],
    windowDays: DeliveryWindowDays = 30,
    actorFilter: DeliveryActorFilter = "all",
  ): Promise<LocalDeliveryReport> =>
    invoke<LocalDeliveryReport>("cmd_delivery_report", {
      repoPaths,
      windowDays,
      actorFilter,
    }),

  syncPrHistory: async (
    repoPath: string,
    limit = 100,
  ): Promise<PrHistorySyncResult> =>
    invoke<PrHistorySyncResult>("cmd_delivery_sync_prs", {
      repoPath,
      limit,
    }),
};
