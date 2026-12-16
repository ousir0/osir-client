import { invoke } from "@tauri-apps/api/core";
import { providersApi, proxyApi } from "@/lib/api";
import { aggregationIntent } from "./aggregation";
import { connectionKind, type ConnectionModeView } from "./connectionMode";
import { TOOL_IDS, type ConnectionToolId } from "./providerConfig";
import type { LocalToolInstallation } from "./toolsApi";

export type QuickTool = ConnectionToolId | "workbuddy";
type WorkBuddyConfig = {
  revision: string;
  models: { id: string; managed: boolean }[];
};
const workBuddyConfig = () => invoke<WorkBuddyConfig>("osir_workbuddy_config");
export async function saveWorkBuddyModel(
  generation: number,
  keyId: number,
  model: string | string[],
  expectedGroupId?: number | null,
) {
  const modelIds = Array.isArray(model) ? model : [model];
  const { revision } = await workBuddyConfig();
  const saved = await invoke<WorkBuddyConfig>("osir_workbuddy_save_models", {
    ...(expectedGroupId === undefined
      ? {}
      : { expectedGroupId: expectedGroupId ?? 0 }),
    request: {
      keyId,
      generation,
      modelIds,
      expectedRevision: revision,
      supportsToolCall: true,
      supportsImages: false,
      supportsReasoning: false,
    },
  });
  if (
    !modelIds.every((id) =>
      saved.models.some((row) => row.managed && row.id === id),
    )
  )
    throw new Error("未确认模型已保存，请重新读取。");
}
export function setupState(info?: LocalToolInstallation) {
  if (!info || info.error || (info.id === "codex" && info.kind === "cli"))
    return "unknown";
  if (info.status === "installed" && info.installed) return "ready";
  return info.status === "not_installed" && !info.installed
    ? "missing"
    : "unknown";
}
export function setupChoices(items: LocalToolInstallation[]) {
  const rank = { ready: 0, missing: 1, unknown: 2 };
  return ([...TOOL_IDS, "workbuddy", "claude-desktop", "dsh"] as const)
    .map((id) => ({
      id,
      info: items.find((item) => item.id === id),
    }))
    .sort((a, b) => rank[setupState(a.info)] - rank[setupState(b.info)]);
}
export async function usesApi(tool: QuickTool) {
  if (tool === "workbuddy")
    return (await workBuddyConfig()).models.some((row) => row.managed);
  if (tool === "dsh") return !!(await providersApi.getCurrent(tool));
  const result = await invoke<ConnectionModeView>("osir_get_connection_mode", {
    tool,
  });
  return connectionKind(result.mode) === "api_key";
}
export type SetupSelection = {
  tool: QuickTool;
  providerId: string;
  keyId: number;
  model: string;
  models?: string[];
  generation: number;
};
export async function activateSetup({
  tool,
  providerId,
  model,
}: SetupSelection) {
  if (tool === "workbuddy") return;
  if (tool === "dsh") {
    await providersApi.switch(providerId, tool);
    return;
  }
  await invoke("osir_set_connection_mode", {
    tool,
    providerId,
    mode: "api_key",
    aggregation: tool === "codex" && aggregationIntent(),
    ...(tool === "opencode" ? { modelId: providerId + "/" + model } : {}),
  });
}
async function selectedProvider(
  tool: QuickTool,
  providerId: string,
  model: string,
  models: string[] = [model],
) {
  if (tool === "workbuddy") {
    const local = (await workBuddyConfig()).models;
    return (
      models.length > 0 &&
      models.every((id) => local.some((row) => row.managed && row.id === id))
    );
  }
  if (tool === "claude-desktop") {
    const status = await providersApi.getClaudeDesktopStatus();
    return (
      status.configured &&
      status.activeProviderId === providerId &&
      status.mode === "proxy" &&
      status.proxyRunning &&
      status.gatewayTokenConfigured &&
      !status.staleRawModels &&
      !status.missingRouteMappings &&
      !!status.expectedBaseUrl &&
      status.actualBaseUrl === status.expectedBaseUrl
    );
  }
  if (tool === "opencode")
    return (
      (await providersApi.getOpenCodeDefaultModel()) ===
      providerId + "/" + model
    );
  if (tool === "codex") {
    const mode = await proxyApi.getAppMode(tool);
    if (mode.mode !== "direct")
      return mode.attached && mode.routeProviderId === providerId;
  }
  return (await providersApi.getCurrent(tool)) === providerId;
}
export async function verifySetup({
  tool,
  providerId,
  keyId,
  model,
  models,
  generation,
}: SetupSelection) {
  if (
    (models !== undefined && (!models.length || !models.includes(model))) ||
    (tool !== "workbuddy" && tool !== "dsh" && !(await usesApi(tool))) ||
    !(await selectedProvider(tool, providerId, model, models))
  )
    return "inactive";
  const result = await invoke<{ generation: number; models: { id: string }[] }>(
    "osir_account_key_models",
    { keyId, generation },
  );
  return result.generation === generation &&
    (models ?? [model]).every((id) =>
      result.models.some((entry) => entry.id === id),
    )
    ? "verified"
    : "unlisted";
}
