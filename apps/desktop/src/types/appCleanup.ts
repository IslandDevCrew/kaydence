import { invoke, isTauri } from "@tauri-apps/api/core";
import type { HistorySession } from "./ipc";

export type CleanupTarget = NonNullable<HistorySession["target_app"]>;
export type AppDial = "raw" | "light";
export interface AppCleanupRule { app: CleanupTarget; dial: AppDial }

let demoRules: AppCleanupRule[] = [];

export async function listAppCleanupRules(): Promise<AppCleanupRule[]> {
  return isTauri() ? invoke<AppCleanupRule[]>("list_app_cleanup_rules") : demoRules;
}

export async function setAppCleanupRule(target: CleanupTarget, dial: AppDial | null): Promise<AppCleanupRule[]> {
  if (isTauri()) return invoke<AppCleanupRule[]>("set_app_cleanup_rule", { target, dial });
  demoRules = demoRules.filter(rule => rule.app.id !== target.id);
  if (dial) demoRules.push({ app: target, dial });
  return demoRules;
}
