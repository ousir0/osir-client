import { createPortal } from "react-dom";
import { useRef, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { useQueryClient } from "@tanstack/react-query";
import {
  groupFit,
  type SetupGroup,
  type SetupTool,
} from "./setupCompatibility";
import type { AccountSession } from "./accountApi";
import type { AccountKey } from "./AccountConnection";

export function SetupKeyGroup({
  tool,
  selected,
  groups,
  generation,
  footer,
  granted,
  onBusy,
  onChanged,
  onClose,
}: {
  tool: SetupTool;
  selected: AccountKey;
  groups: SetupGroup[];
  generation: number;
  footer: HTMLElement | null;
  granted: boolean;
  onBusy: (busy: boolean) => void;
  onChanged: (key: AccountKey, note: string) => void;
  onClose: () => void;
}) {
  const query = useQueryClient();
  const choices = groups
    .filter(
      (g) =>
        g.id > 0 &&
        g.id !== selected.group_id &&
        groupFit(tool, g) !== "blocked",
    )
    .sort(
      (a, b) =>
        Number(groupFit(tool, b) === "preferred") -
        Number(groupFit(tool, a) === "preferred"),
    );
  const [target, setTarget] = useState("");
  const [authorized, setAuthorized] = useState(granted);
  const [operation, setOperation] = useState<"authorize" | "save">();
  const [error, setError] = useState("");
  const running = useRef(false);
  const group = choices.find((g) => String(g.id) === target);
  async function submit() {
    if (running.current || !group) return;
    running.current = true;
    onBusy(true);
    setError("");
    setOperation(authorized ? "save" : "authorize");
    try {
      if (!authorized) {
        const session = await invoke<AccountSession>(
          "osir_authorize_key_group",
          { generation },
        );
        if (session.generation !== generation || !session.canChangeKeyGroup)
          throw new Error();
        setAuthorized(true);
        return;
      }
      const result = await invoke<{
        key: AccountKey;
        synchronized: boolean;
        updatedConnections: number;
      }>("osir_change_key_group", {
        keyId: selected.id,
        generation,
        expectedGroupId: selected.group_id,
        groupId: group.id,
      });
      if (result.key.id !== selected.id || result.key.group_id !== group.id)
        throw new Error();
      const notice = result.synchronized
        ? result.updatedConnections
          ? "已切换分组。请核对这把密钥在其他工具中的模型。"
          : "分组已切换。"
        : "云端分组已切换，部分本机连接未同步。请在对应工具的配置中重新选择这把密钥。";
      onChanged(result.key, notice);
    } catch {
      setError(
        authorized
          ? "未能确认分组切换，请刷新密钥后查看结果。"
          : "授权未完成，请用当前 OSIR 账户重试。",
      );
    } finally {
      if (authorized) {
        await query.invalidateQueries({
          queryKey: ["osir-account", generation, "keys"],
        });
        await query.invalidateQueries({
          queryKey: ["osir-account", generation, "connection-details"],
        });
        await query.invalidateQueries({ queryKey: ["providers"] });
        await query.invalidateQueries({ queryKey: ["osir-providers"] });
      }
      running.current = false;
      onBusy(false);
      setOperation(undefined);
    }
  }
  return (
    <section className="setup-key-change" aria-label="切换密钥分组">
      <div className="setup-selection">
        <strong>{selected.name}</strong>
        <span>{selected.masked_key}</span>
        <span>
          {groups.find((g) => g.id === selected.group_id)?.name ||
            selected.group?.name ||
            "未绑定分组"}
        </span>
      </div>
      <label>
        切换到
        <select
          autoFocus
          value={target}
          disabled={!!operation}
          onChange={(e) => setTarget(e.target.value)}
        >
          <option value="">
            {choices.length ? "选择分组" : "没有其他适用的分组"}
          </option>
          {choices.map((g) => (
            <option key={g.id} value={g.id}>
              {g.name || "分组 #" + g.id}
            </option>
          ))}
        </select>
      </label>
      <p>
        切换后，所有使用这把密钥的工具都会使用新分组的模型和计费规则。已选模型可能需要更换。
      </p>
      {!authorized && (
        <p className="osir-muted">
          首次切换需要在浏览器授权。授权后回到这里确认切换。
        </p>
      )}
      {error && (
        <p role="alert" className="osir-error">
          {error}
        </p>
      )}
      {footer &&
        createPortal(
          <div className="setup-group-actions">
            {operation === "authorize" ? (
              <button
                type="button"
                onClick={() =>
                  void invoke("osir_cancel_key_group_authorization", {
                    generation,
                  }).catch(() => setError("取消失败，请重试。"))
                }
              >
                取消授权
              </button>
            ) : (
              <button type="button" disabled={!!operation} onClick={onClose}>
                取消
              </button>
            )}
            <button
              type="button"
              className="primary"
              disabled={!group || !!operation}
              onClick={() => void submit()}
            >
              {operation === "authorize"
                ? "等待浏览器授权…"
                : operation === "save"
                  ? "正在切换…"
                  : authorized
                    ? "确认切换"
                    : "去授权"}
            </button>
          </div>,
          footer,
        )}
    </section>
  );
}
