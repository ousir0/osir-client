import { Channel, invoke } from "@tauri-apps/api/core";
import { useQuery } from "@tanstack/react-query";
import { useRef, useState } from "react";
import { isUpdateAvailable } from "@/lib/version";
import type { LocalToolInstallation } from "./toolsApi";
import "./workbuddy-install.css";

type Package = { platform: "macos" | "windows"; version: string; size: number };
type Progress = {
  phase: "downloading" | "verifying" | "installing";
  bytes: number;
  total: number;
};
const safeMessages = new Set([
  "安装正在进行，请稍后再试",
  "下载失败，请检查网络或代理设置后重试",
  "无法保存安装包，请检查磁盘空间和文件权限",
  "安装包校验失败，请重新下载或使用官网安装",
  "安装状态已变化，请重新检测后再试",
  "没有确认安装完成，请重新检测或使用官网安装",
  "已取消下载",
  "请先保存工作并退出 WorkBuddy，再重试更新",
  "应用程序目录不可写，请在 WorkBuddy 中检查更新或使用官网安装",
  "无法安装到应用程序目录，请检查权限或使用官网安装",
  "请在访达中推出 WorkBuddy 安装盘后重试",
]);
export function useBuddyPackage(enabled: boolean) {
  return useQuery({
    queryKey: ["osir-workbuddy-package"],
    queryFn: () => invoke<Package | null>("osir_workbuddy_package"),
    networkMode: "always",
    staleTime: Infinity,
    enabled,
    retry: false,
    refetchOnWindowFocus: false,
  });
}
export function buddyUpdate(
  info?: LocalToolInstallation,
  pkg?: Package | null,
) {
  if (
    !pkg ||
    info?.status !== "installed" ||
    info.error ||
    !info.installed ||
    !info.version ||
    !/^\d+\.\d+\.\d+(?:\.\d+)?$/.test(info.version)
  )
    return false;
  return isUpdateAvailable(
    info.version.split(".").slice(0, 3).join("."),
    pkg.version,
  );
}
export function WorkBuddyInstaller({
  info,
  onBusy,
  onInstalled,
  onExternal,
  disabled = false,
}: {
  info?: LocalToolInstallation;
  onBusy: (busy: boolean) => void;
  onInstalled?: () => void;
  onExternal?: () => Promise<void>;
  disabled?: boolean;
}) {
  const { data: pkg, isPending } = useBuddyPackage(true);
  const update = buddyUpdate(info, pkg);
  const canInstall =
    !!pkg &&
    (update ||
      (info?.status === "not_installed" && !info.error && !info.installed));
  const [progress, setProgress] = useState<Progress>();
  const [message, setMessage] = useState("");
  const [cancelling, setCancelling] = useState(false);
  const [busy, setBusy] = useState(false);
  const pending = useRef(false);
  async function run(external = false) {
    if (pending.current || disabled || (!canInstall && !external)) return;
    if (external && onExternal) return onExternal();
    pending.current = true;
    setBusy(true);
    onBusy(true);
    setMessage("");
    setCancelling(false);
    try {
      if (external) {
        await invoke("osir_open_workbuddy_download");
        setMessage("请完成安装，再点击“重新检测”。");
        return;
      }
      const channel = new Channel<Progress>();
      channel.onmessage = (p) => {
        if (pending.current) setProgress(p);
      };
      await invoke("osir_workbuddy_install", {
        expectedVersion: info?.version ?? null,
        onProgress: channel,
      });
      setMessage("WorkBuddy 安装完成。");
      onInstalled?.();
    } catch (error) {
      setMessage(
        typeof error === "string" && safeMessages.has(error)
          ? error
          : external
            ? "无法打开下载页，请稍后重试。"
            : "安装未完成，请重新检测后重试。",
      );
    } finally {
      pending.current = false;
      setBusy(false);
      setProgress(undefined);
      onBusy(false);
    }
  }
  async function cancel() {
    setCancelling(true);
    try {
      if (!(await invoke<boolean>("osir_workbuddy_cancel_download")))
        setCancelling(false);
    } catch {
      setCancelling(false);
    }
  }
  const downloading = progress?.phase === "downloading";
  const percent = progress?.total
    ? Math.min(100, Math.floor((progress.bytes * 100) / progress.total))
    : 0;
  const running = update && info?.runtimeStatus === "running";
  return (
    <div className="osir-buddy-install">
      {isPending ? (
        <p role="status">正在检查安装方式…</p>
      ) : canInstall && pkg ? (
        <>
          <strong>
            {update ? info?.version + " → " : "WorkBuddy "}
            {pkg.version} · {Math.round(pkg.size / 1_000_000)} MB
          </strong>
          <p>
            {running
              ? "请先保存工作并退出 WorkBuddy，再点击“重新检测”。"
              : pkg.platform === "windows"
                ? "下载完成后，请在系统安装窗口中确认安装。"
                : update
                  ? "将更新当前安装的 WorkBuddy。"
                  : "将安装到个人目录的“应用程序”文件夹。"}
          </p>
        </>
      ) : (
        <p>
          {info?.installed
            ? "请在 WorkBuddy 中检查是否有更新。"
            : "请通过官网安装，完成后点击“重新检测”。"}
        </p>
      )}
      {busy && (
        <div className="osir-buddy-progress">
          <span role="status">
            {!progress
              ? "正在准备…"
              : downloading
                ? cancelling
                  ? "正在取消下载…"
                  : "正在下载 " + percent + "%"
                : progress.phase === "verifying"
                  ? "正在校验安装包…"
                  : pkg?.platform === "windows"
                    ? "请在系统窗口中完成安装…"
                    : "正在安装…"}
          </span>
          <progress
            aria-label="WorkBuddy 安装进度"
            max={100}
            value={downloading ? percent : undefined}
          />
        </div>
      )}
      <div className="osir-buddy-actions">
        {busy ? (
          downloading && (
            <button disabled={cancelling} onClick={() => void cancel()}>
              取消下载
            </button>
          )
        ) : (
          <>
            {canInstall && (
              <button
                className="primary"
                disabled={disabled || running}
                onClick={() => void run()}
              >
                {update ? "下载并更新" : "下载并安装"}
              </button>
            )}
            <button disabled={disabled} onClick={() => void run(true)}>
              官方下载
            </button>
          </>
        )}
      </div>
      {message && <p role="status">{message}</p>}
    </div>
  );
}
