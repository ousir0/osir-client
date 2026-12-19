import { createPortal } from "react-dom";
import { useQueryClient } from "@tanstack/react-query";
import { useEffect, useRef, useState } from "react";
import { Check, CircleCheck, RefreshCw, X } from "lucide-react";
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogTitle,
} from "@/components/ui/dialog";
import { useToolLifecycleResults } from "@/components/apps/useToolManagement";
import { ConfirmDialog } from "@/components/ConfirmDialog";
import { AccountConnection } from "./AccountConnection";
import { CodexDesktopPanel } from "./CodexDesktopPanel";
import { CliManagement } from "./OsirToolManagement";
import { SupportedToolIcon } from "./SupportedToolIcon";
import { ToolUpdatesProvider, useSetupUpdates } from "./ToolUpdateButton";
import { ToolLaunchButton, canLaunchTool } from "./ToolLaunchButton";
import { setupNames as TOOL_NAMES } from "./setupCompatibility";
import { type QuickTool as ToolId } from "./setupChecks";
import { OsirImageBindingPanel } from "./OsirImageBindingPanel";
import {
  WorkBuddyInstaller,
  buddyUpdate,
  useBuddyPackage,
} from "./WorkBuddyInstaller";
import { settingsApi } from "@/lib/api";
import { invoke } from "@tauri-apps/api/core";
import { isMac, isWindows } from "@/lib/platform";
import { workBuddyLaunchNotice, type WorkBuddyLaunch } from "./workbuddyLaunch";
import type { useLocalTools } from "./toolsApi";
import {
  activateSetup,
  setupChoices,
  setupState,
  usesApi,
  verifySetup,
  type SetupSelection,
} from "./setupChecks";
import "./quick-setup.css";

type Props = {
  inventory: ReturnType<typeof useLocalTools>;
  generation: number;
  accountId?: number;
  disabled: boolean;
  refresh: () => Promise<void>;
  auto: boolean;
};
const dismissed = new Set<string>();
function alreadySeen(key: string) {
  try {
    return dismissed.has(key) || !!localStorage.getItem(key);
  } catch {
    return dismissed.has(key);
  }
}
export function QuickSetup(props: Props) {
  const { inventory, accountId, disabled } = props;
  const [open, setOpen] = useState(false);
  const marker = "osir.quickSetup." + accountId;
  useEffect(() => {
    if (
      !props.auto ||
      !accountId ||
      disabled ||
      open ||
      alreadySeen(marker) ||
      inventory.isPending ||
      inventory.isFetching
    )
      return;
    let active = true;
    const installed = setupChoices(inventory.data ?? []).filter(
      ({ info }) => info?.installed,
    );
    void Promise.all(
      installed.map(({ id }) => usesApi(id).catch(() => false)),
    ).then((flags) => {
      if (!active) return;
      if (flags.some(Boolean)) dismissed.add(marker);
      else setOpen(true);
    });
    return () => {
      active = false;
    };
  }, [
    props.auto,
    accountId,
    marker,
    disabled,
    open,
    inventory.data,
    inventory.isPending,
    inventory.isFetching,
  ]);
  function close() {
    dismissed.add(marker);
    try {
      localStorage.setItem(marker, "seen");
    } catch {
      /* Keep the in-memory preference. */
    }
    setOpen(false);
  }
  return (
    <>
      <button
        className="setup-trigger"
        disabled={disabled}
        onClick={() => setOpen(true)}
      >
        快速配置
      </button>
      {open && <SetupDialog {...props} close={close} />}
    </>
  );
}

type Step = "choose" | "install" | "connect" | "model" | "check";
function SetupDialog({
  inventory,
  generation,
  refresh,
  close,
}: Props & { close: () => void }) {
  const query = useQueryClient();
  const [step, setStep] = useState<Step>("choose");
  const [choice, choose] = useState<ToolId>();
  const [busy, setBusy] = useState(false);
  const [codexReady, setCodexReady] = useState(false);
  const [working, setWorking] = useState(false);
  const [dirty, setDirty] = useState(false);
  const [editing, setEditing] = useState(false);
  const [groupEditing, setGroupEditing] = useState(false);
  const [discard, setDiscard] = useState<"back" | "close">();
  const [saved, setSaved] = useState<SetupSelection>();
  const [result, setResult] = useState<
    "applying" | "checking" | "failed" | "inactive" | "unlisted" | "verified"
  >("applying");
  const [footer, setFooter] = useState<HTMLDivElement | null>(null);
  const body = useRef<HTMLDivElement>(null);
  const mounted = useRef(false);
  useEffect(() => {
    mounted.current = true;
    return () => {
      mounted.current = false;
    };
  }, []);
  useEffect(() => {
    if (body.current) {
      body.current.scrollTop = 0;
      body.current
        .querySelector<HTMLElement>("h2")
        ?.focus({ preventScroll: true });
    }
  }, [step]);
  const items = inventory.data ?? [];
  const choices = setupChoices(items);
  const tool = choice ?? choices[0].id;
  const name = TOOL_NAMES[tool];
  const info = items.find((i) => i.id === tool);
  const windows = isWindows();
  const manageCodex = tool === "codex" && (windows || isMac());
  const ready =
    manageCodex && step === "install"
      ? codexReady
      : !inventory.isError &&
        !inventory.isFetching &&
        setupState(info) === "ready";
  const locked = busy || working;
  const history = useToolLifecycleResults();
  const lifecycle =
    tool === "workbuddy" || tool === "claude-desktop"
      ? undefined
      : history.get(tool);
  const previous = useRef(lifecycle);
  const [completed, setCompleted] = useState(false);
  useEffect(() => {
    if (step !== "install") {
      setCodexReady(false);
      setCompleted(false);
    }
  }, [step]);
  useEffect(() => {
    if (
      step === "install" &&
      tool !== "codex" &&
      lifecycle !== previous.current &&
      lifecycle?.status === "success" &&
      lifecycle.action !== "uninstall"
    )
      setCompleted(true);
    previous.current = lifecycle;
  }, [step, lifecycle, tool]);
  useEffect(() => {
    if (!completed || busy || step !== "install") return;
    if (manageCodex) {
      if (codexReady) setStep("connect");
      return;
    }
    setCompleted(false);
    setWorking(true);
    void inventory
      .refetch()
      .then((fresh) => {
        if (
          !fresh.isError &&
          setupState(fresh.data?.find((item) => item.id === tool)) === "ready"
        )
          setStep("connect");
      })
      .finally(() => setWorking(false));
  }, [completed, busy, step, tool, inventory.refetch, manageCodex, codexReady]);

  function leave(action: "back" | "close", confirmed = false) {
    if (locked) return;
    if (action === "back" && step === "model") {
      setStep("connect");
      return;
    }
    if (!confirmed && (dirty || editing)) {
      setDiscard(action);
      return;
    }
    setDiscard(undefined);
    if (action === "close") close();
    else {
      setDirty(false);
      setEditing(false);
      setStep("choose");
    }
  }
  async function check(selection: SetupSelection, apply: boolean) {
    setWorking(true);
    try {
      if (apply) {
        setResult("applying");
        try {
          await activateSetup(selection);
        } catch {
          // The write may have completed. Reconcile before offering another write.
        } finally {
          void refresh().catch(() => {});
        }
      }
      if (!mounted.current) return;
      setResult("checking");
      setResult(await verifySetup(selection));
    } catch {
      setResult("failed");
    } finally {
      setWorking(false);
    }
  }
  const stage =
    step === "check" ? 3 : step === "model" ? 2 : step === "connect" ? 1 : 0;
  const verified = result === "verified";
  return (
    <Dialog
      open
      onOpenChange={(v) => {
        if (!v) leave("close");
      }}
    >
      <DialogContent
        data-step={step}
        className="osir-drawer osir-connection-drawer osir-setup"
        onOpenAutoFocus={(e) => {
          e.preventDefault();
          body.current?.querySelector<HTMLElement>("h2")?.focus();
        }}
      >
        <div className="setup-top">
          <ol>
            {["选择工具", "选择密钥", "选择模型", "检查配置"].map(
              (label, i) => (
                <li
                  key={label}
                  aria-current={stage === i ? "step" : undefined}
                  data-done={stage > i || verified}
                >
                  <span>
                    {stage > i || verified ? <Check size={14} /> : i + 1}
                  </span>
                  {label}
                </li>
              ),
            )}
          </ol>
          <button
            className="setup-dismiss"
            aria-label={verified ? "完成" : "稍后配置"}
            title={verified ? "完成" : "稍后配置"}
            disabled={locked}
            onClick={() => leave("close")}
          >
            <X size={18} />
          </button>
        </div>
        <div className="setup-body" ref={body}>
          <div className="setup-heading">
            {step !== "choose" && (
              <span className="setup-brand">
                <SupportedToolIcon id={tool} size={30} />
              </span>
            )}
            <div>
              <DialogTitle tabIndex={-1}>
                {step === "choose"
                  ? "你想使用哪个工具？"
                  : step === "install"
                    ? manageCodex
                      ? "管理 Codex"
                      : (ready ? "更新 " : "安装 ") + name
                    : step === "connect"
                      ? groupEditing
                        ? "切换密钥分组"
                        : "为 " + name + " 选择密钥"
                      : step === "model"
                        ? tool === "workbuddy"
                          ? "为 WorkBuddy 添加模型"
                          : "为 " + name + " 配置模型"
                        : verified
                          ? tool === "workbuddy"
                            ? "WorkBuddy 自定义模型已保存"
                            : name + " 配置已生效"
                          : "检查 " + name + " 配置"}
              </DialogTitle>
              <DialogDescription>
                {step === "choose"
                  ? "已安装的工具排在前面。先配置一个，其他工具可以稍后添加。"
                  : step === "install"
                    ? manageCodex
                      ? "检查本机安装、更新或修复 Codex。"
                      : tool === "claude-desktop"
                        ? ready
                          ? "请在 Claude 桌面客户端内检查更新。完成后可使用当前版本继续。"
                          : "请按官方提示完成安装。若无法访问，请检查网络或系统代理。"
                        : tool === "workbuddy"
                          ? "安装完成后将自动检测，确认版本后即可继续。"
                          : "安装完成后会自动检测并进入密钥选择。"
                    : step === "connect"
                      ? groupEditing
                        ? "为这把密钥选择一个适用于 " + name + " 的分组。"
                        : tool === "claude"
                          ? "优先使用 Claude 分组，也可选择其他支持 Claude Code 的分组。"
                          : "密钥决定可用的模型和计费分组。已有密钥可以直接使用。"
                      : step === "model"
                        ? tool === "workbuddy"
                          ? "勾选要添加的模型，保存后在 WorkBuddy 中选择使用。"
                          : tool === "claude"
                            ? "可直接使用推荐配置，也可以分别指定不同任务的模型。"
                            : "勾选要使用的模型。更换默认模型后，可以取消勾选或移除原来的默认项。"
                        : verified
                          ? "已核对所选模型和本机配置。"
                          : working
                            ? "正在核对已保存的连接。"
                            : "连接已保存，尚未确认生效。"}
              </DialogDescription>
            </div>
          </div>
          {step === "choose" && (
            <ToolUpdatesProvider
              desktop
              installations={
                windows
                  ? items.map((item) =>
                      item.id === "codex" ? { ...item, path: null } : item,
                    )
                  : items
              }
              onManageDesktop={() => setStep("install")}
            >
              <Picker
                inventory={inventory}
                tool={tool}
                choose={choose}
                next={(s, id = tool) => {
                  choose(id);
                  setStep(s);
                }}
              />
            </ToolUpdatesProvider>
          )}
          {step === "install" &&
            (tool === "claude-desktop" ? (
              <ClaudeInstaller onBusy={setBusy} />
            ) : tool === "workbuddy" ? (
              <WorkBuddyInstaller
                info={info}
                onBusy={setBusy}
                onInstalled={() => setCompleted(true)}
              />
            ) : tool === "codex" ? (
              <CodexDesktopPanel
                desktop
                onBusyChange={setBusy}
                onInstallationReadyChange={
                  manageCodex ? setCodexReady : undefined
                }
                setupFooter={footer}
                onInstalled={() => setCompleted(true)}
              />
            ) : (
              <CliManagement
                guided
                toolIds={[tool]}
                onBlockedChange={setBusy}
              />
            ))}
          {(step === "connect" || step === "model") && (
            <AccountConnection
              guided={{
                modelStep: step === "model",
                onGroupEdit: setGroupEditing,
                footer,
                next: () => setStep("model"),
              }}
              tool={tool}
              preview={false}
              onBusy={setBusy}
              onCreationDirty={setEditing}
              onDirtyChange={setDirty}
              onSaved={() => void refresh()}
              onGuidedSave={(providerId, keyId, model, models) => {
                const selection = {
                  tool,
                  keyId,
                  model,
                  models,
                  generation,
                  providerId,
                };
                setSaved(selection);
                setDirty(false);
                setEditing(false);
                setStep("check");
                void check(selection, tool !== "workbuddy");
              }}
            />
          )}
          {step === "check" && saved && (
            <div className="setup-result" aria-live="polite">
              {working ? (
                <p role="status">
                  {result === "applying"
                    ? "正在应用配置…"
                    : "正在核对当前连接和模型列表…"}
                </p>
              ) : verified ? (
                <>
                  <div className="setup-summary">
                    <CircleCheck size={21} />
                    <span>
                      {tool === "workbuddy" ? "自定义模型" : "当前模型"}
                    </span>
                    <strong>
                      {tool === "workbuddy" && (saved.models?.length ?? 0) > 1
                        ? "已添加 " + saved.models!.length + " 个模型"
                        : saved.model}
                    </strong>
                  </div>
                  {tool === "codex" && (
                    <OsirImageBindingPanel
                      preferredProvider={saved.providerId}
                    />
                  )}
                  <p>
                    {tool === "workbuddy"
                      ? (saved.models?.length ?? 0) > 1
                        ? "请在 WorkBuddy 的模型菜单中选择刚添加的模型。"
                        : "请在模型菜单中选择 " + saved.model + "。"
                      : !ready
                        ? "请重新检测工具。"
                        : !canLaunchTool(info) ||
                            (info?.runtimeStatus === "running" &&
                              !info.restartSupported)
                          ? "请手动重新打开工具。"
                          : info?.runtimeStatus === "running"
                            ? "保存正在进行的工作，再重启工具。"
                            : info?.kind === "desktop" || tool === "codex"
                              ? "打开 " + name + "，新建对话。"
                              : "请选择项目文件夹，在新终端中使用。"}{" "}
                    试发一条消息确认能否对话，使用模型可能产生费用。
                  </p>
                  {footer &&
                    createPortal(
                      <>
                        {tool === "workbuddy" && ready ? (
                          <BuddyAction
                            onBusy={setBusy}
                            running={info?.runtimeStatus === "running"}
                          />
                        ) : ready &&
                          canLaunchTool(info) &&
                          !(
                            info?.runtimeStatus === "running" &&
                            !info.restartSupported
                          ) ? (
                          <ToolLaunchButton
                            preferRestart
                            tool={tool}
                            installation={info}
                            desktop
                            className="primary"
                            onBusyChange={setBusy}
                          />
                        ) : (
                          <button onClick={() => void inventory.refetch()}>
                            重新检测
                          </button>
                        )}
                      </>,
                      footer,
                    )}
                </>
              ) : (
                <>
                  <p role="alert">
                    {result === "inactive"
                      ? tool === "workbuddy"
                        ? "未找到已保存的模型，请检查 WorkBuddy 设置。"
                        : "当前连接与所选连接不一致，请重新应用。"
                      : result === "unlisted"
                        ? "密钥的模型列表中未找到所选模型，请在工具页检查分组和模型。"
                        : "暂时无法确认配置。请检查网络后重试，无需再次创建密钥。"}
                  </p>
                  {footer &&
                    createPortal(
                      <button
                        className="primary"
                        onClick={() => void check(saved, result === "inactive")}
                      >
                        {result === "inactive" && tool !== "workbuddy"
                          ? "重新应用"
                          : "重新检查"}
                      </button>,
                      footer,
                    )}
                </>
              )}
            </div>
          )}
        </div>
        {step !== "choose" && (
          <div className="setup-bottom">
            {step === "check" ? (
              <button disabled={locked} onClick={() => leave("close")}>
                {verified ? "返回工作台" : "关闭"}
              </button>
            ) : groupEditing ? null : (
              <button disabled={locked} onClick={() => leave("back")}>
                上一步
              </button>
            )}
            {step === "install" && (
              <>
                <button
                  disabled={locked || inventory.isFetching}
                  onClick={() => {
                    void inventory.refetch();
                    if (tool === "codex") {
                      void query.invalidateQueries({
                        queryKey: ["osir-codex-desktop"],
                      });
                      void query.invalidateQueries({
                        queryKey: ["osir-codex-install-local"],
                      });
                    }
                  }}
                >
                  重新检测
                </button>
                <button
                  className={tool === "codex" ? "" : "primary"}
                  disabled={locked || !ready}
                  onClick={() => setStep("connect")}
                >
                  {ready ? "使用当前版本" : "下一步"}
                </button>
              </>
            )}
            <div className="setup-cta" ref={setFooter} />
          </div>
        )}
        <ConfirmDialog
          isOpen={!!discard}
          title="放弃未保存的设置？"
          message="已在账户中创建的密钥会保留。"
          confirmText="放弃设置"
          onCancel={() => setDiscard(undefined)}
          onConfirm={() => discard && leave(discard, true)}
        />
      </DialogContent>
    </Dialog>
  );
}

function Picker({
  inventory,
  tool,
  choose,
  next,
}: {
  inventory: Props["inventory"];
  tool: ToolId;
  choose: (id: ToolId) => void;
  next: (step: Step, tool?: ToolId) => void;
}) {
  const updates = useSetupUpdates();
  const choices = setupChoices(inventory.data ?? []);
  const current = choices.find((c) => c.id === tool)!;
  const status = setupState(current.info);
  const desktopCodex = isWindows() || isMac();
  const manageCodex = tool === "codex" && desktopCodex;
  const { data: buddy } = useBuddyPackage(tool === "workbuddy");
  const update =
    tool === "workbuddy" && buddy && buddyUpdate(current.info, buddy)
      ? { latest: buddy.version }
      : updates?.updateFor(tool, current.info);
  if (inventory.isPending) return <p role="status">正在检测本机工具…</p>;
  if (inventory.isError)
    return (
      <p role="alert">
        工具检测失败。
        <button onClick={() => void inventory.refetch()}>重新检测</button>
        {desktopCodex && (
          <button onClick={() => next("install", "codex")}>管理 Codex</button>
        )}
      </p>
    );
  return (
    <>
      <div className="setup-options">
        {choices.map(({ id, info }) => {
          const state = setupState(info);
          return (
            <button
              key={id}
              aria-pressed={tool === id}
              onClick={() => choose(id)}
            >
              <SupportedToolIcon id={id} size={26} />
              <span>
                <strong>{TOOL_NAMES[id]}</strong>
                <small>
                  {state === "ready"
                    ? "已安装" + (info?.version ? " · " + info.version : "")
                    : state === "missing"
                      ? "未安装"
                      : "未能确认安装状态"}
                </small>
              </span>
              {tool === id && <Check size={17} />}
            </button>
          );
        })}
      </div>
      <div className="setup-bottom">
        <button
          disabled={inventory.isFetching}
          onClick={() => void inventory.refetch()}
        >
          <RefreshCw size={14} />
          重新检测
        </button>
        {manageCodex ? (
          <>
            {update && <span>可更新至 {update.latest}</span>}
            <button
              className={status === "ready" ? "" : "primary"}
              onClick={() => next("install")}
            >
              {status === "missing" ? "安装 " + TOOL_NAMES[tool] : "管理 Codex"}
            </button>
          </>
        ) : (tool === "workbuddy" || tool === "claude-desktop") &&
          status === "ready" &&
          !update ? (
          <button onClick={() => next("install")}>查看更新方式</button>
        ) : update ? (
          <>
            <span>可更新至 {update.latest}</span>
            <button onClick={() => next("install")}>去更新</button>
          </>
        ) : updates?.checking ? (
          <span>正在检查更新…</span>
        ) : null}
        {(manageCodex ? status === "ready" : status !== "unknown") && (
          <button
            className="primary"
            disabled={inventory.isFetching}
            onClick={() => next(status === "ready" ? "connect" : "install")}
          >
            {status === "missing"
              ? "安装 " + TOOL_NAMES[tool]
              : update
                ? "使用当前版本"
                : "下一步"}
          </button>
        )}
      </div>
    </>
  );
}

function BuddyAction({
  running,
  onBusy,
}: {
  running?: boolean;
  onBusy: (value: boolean) => void;
}) {
  const [confirm, setConfirm] = useState(false);
  const [busy, setBusy] = useState(false);
  const [reload, setReload] = useState(!!running);
  const [message, setMessage] = useState("");
  async function run() {
    if (busy) return;
    setBusy(true);
    onBusy(true);
    setConfirm(false);
    try {
      const result = await invoke<WorkBuddyLaunch>(
        "osir_launch_workbuddy",
        reload ? { restart: true } : undefined,
      );
      setMessage(workBuddyLaunchNotice(result, true, reload));
      setReload(result.alreadyRunning && !result.restarted);
    } catch {
      setMessage("未能打开 WorkBuddy，请手动重新打开。");
    } finally {
      setBusy(false);
      onBusy(false);
    }
  }
  return (
    <>
      <button
        className="primary"
        disabled={busy}
        onClick={() => (reload ? setConfirm(true) : void run())}
      >
        {busy ? "正在处理…" : reload ? "重启 WorkBuddy" : "打开 WorkBuddy"}
      </button>
      {message && <p role="status">{message}</p>}
      <ConfirmDialog
        isOpen={confirm}
        title="重启 WorkBuddy？"
        message="重启会中断当前对话，未保存的内容可能丢失。"
        confirmText="确认重启"
        onCancel={() => setConfirm(false)}
        onConfirm={() => void run()}
      />
    </>
  );
}

function ClaudeInstaller({ onBusy }: { onBusy: (value: boolean) => void }) {
  const [message, setMessage] = useState("");
  const [pending, setPending] = useState(false);
  async function open() {
    if (pending) return;
    onBusy(true);
    setPending(true);
    try {
      await settingsApi.openExternal("https://claude.ai/download");
      setMessage("请在系统中完成安装，再点击“重新检测”。");
    } catch {
      setMessage("无法打开官方下载页，请检查网络后重试。");
    } finally {
      onBusy(false);
      setPending(false);
    }
  }
  return (
    <>
      <button disabled={pending} onClick={() => void open()}>
        打开官方下载页
      </button>
      {message && <p role="status">{message}</p>}
    </>
  );
}
