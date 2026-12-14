import { invoke } from "../ipc/invoke";

export interface TurnCheckpointSettings {
  enabled: boolean;
}

/** Reads stored `turn_checkpoints` settings from `tools.json`. */
export function getTurnCheckpointSettings(): Promise<TurnCheckpointSettings> {
  return invoke<TurnCheckpointSettings>("cmd_turn_checkpoint_settings");
}

/** Persists `turn_checkpoints` settings to `tools.json`. */
export function saveTurnCheckpointSettings(
  settings: TurnCheckpointSettings,
): Promise<TurnCheckpointSettings> {
  return invoke<TurnCheckpointSettings>("cmd_turn_checkpoint_settings_save", {
    settings,
  });
}
