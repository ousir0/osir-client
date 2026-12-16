import {
  isAgyGatewayModel,
  isCodexConversationModel,
  TOOL_NAMES,
  type ConnectionToolId,
} from "./providerConfig";
import { defaultConnectionModel } from "./modelDefaults";

export type SetupTool = ConnectionToolId | "workbuddy";
export const setupNames = { ...TOOL_NAMES, workbuddy: "WorkBuddy" };
export type SetupGroup = {
  id: number;
  name?: string;
  platform?: string;
  status?: string;
  allow_messages_dispatch?: boolean;
  claude_code_only?: boolean;
  subscription_type?: string;
  allow_image_generation?: boolean;
};
const messagesPlatforms = new Set([
  "anthropic",
  "grok",
  "kimi",
  "zhipu",
  "deepseek",
  "minimax",
  "opencode_go",
  "command_code",
  "cline",
  "antigravity",
]);
export function groupFit(tool: SetupTool, group?: SetupGroup) {
  if (!group) return "unknown";
  const platform = group.platform?.toLowerCase();
  if (
    (group.status && group.status !== "active") ||
    (group.claude_code_only && tool !== "claude")
  )
    return "blocked";
  if (
    /^(image|video|audio|sora)$/.test(platform ?? "") ||
    /(?:仅|纯|专用)(?:图像|图片|绘图|生图|视频)|(?:图像|图片|绘图|生图|视频)(?:专用|生成专线)|image[ -]?only|video[ -]?only|^(?:图片|视频|生图|绘图|图像|视频生成|图片生成|image|video)$/i.test(
      group.name ?? "",
    )
  )
    return "blocked";
  if (!platform) return "unknown";
  if (tool === "gemini" || tool === "agy")
    return platform === "gemini"
      ? "preferred"
      : platform === "composite"
        ? "unknown"
        : "blocked";
  if (tool === "claude" || tool === "claude-desktop") {
    if (platform === "anthropic") return "preferred";
    if (platform === "openai")
      return group.allow_messages_dispatch === true ? "compatible" : "blocked";
    if (group.allow_messages_dispatch || messagesPlatforms.has(platform))
      return "compatible";
    return platform === "gemini" ? "blocked" : "unknown";
  }
  return platform === "openai"
    ? "preferred"
    : messagesPlatforms.has(platform)
      ? "compatible"
      : "unknown";
}
export function setupModel(
  tool: SetupTool,
  entry: {
    id: string;
    outputModalities?: string[];
    modalities?: { output?: string[] };
  },
) {
  if (!isCodexConversationModel(entry.id, entry)) return false;
  const outputs = entry.outputModalities ?? entry.modalities?.output;
  if (
    Array.isArray(outputs) &&
    outputs.length > 0 &&
    !outputs.some((o) => typeof o === "string" && o.toLowerCase() === "text")
  )
    return false;
  const id = entry.id.toLowerCase().split("/").pop() ?? "";
  if (
    !id ||
    /(?:^|[-_.: ])(?:video|image|imagine|imagen|veo\d*|sora\d*|kling|seedance|seedream|wan\d+|flux|dall-e|midjourney|embedding[s]?|rerank|tts|audio|whisper|transcribe|realtime|music|moderation)(?:$|[-_.: ])/i.test(
      id,
    )
  )
    return false;
  if (tool === "agy" && !isAgyGatewayModel(entry.id, entry)) return false;
  return (tool !== "gemini" && tool !== "agy") || /^gemini[-.]/.test(id);
}
export function recommendedModel(tool: SetupTool, ids: string[], current = "") {
  return defaultConnectionModel(
    tool === "workbuddy" ? "opencode" : tool === "agy" ? "gemini" : tool,
    ids,
    current,
  );
}
