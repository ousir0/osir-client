import { X, Search, RefreshCw } from "lucide-react";
import { recommendedModel, type SetupTool } from "./setupCompatibility";

export type ModelDraft = {
  excluded: string[];
  removed: string[];
  roles: Record<string, string>;
  previous: string[];
};
export const newModelDraft = (): ModelDraft => ({
  excluded: [],
  removed: [],
  roles: {},
  previous: [],
});
const roles = [
  ["quick", "快速模型", "haiku"],
  ["primary", "主要模型", "sonnet"],
  ["advanced", "高级模型", "opus"],
] as const;
export function modelChoice(
  tool: SetupTool,
  available: string[],
  model: string,
  draft: ModelDraft,
) {
  const limit =
    tool === "workbuddy" ? 50 : tool === "claude-desktop" ? 200 : 1000;
  const rows = available.filter((id) => !draft.removed.includes(id));
  const checked = rows.filter((id) => !draft.excluded.includes(id));
  const primary = tool === "workbuddy" ? checked[0] || "" : model;
  const claudeRoles = Object.fromEntries(
    roles.map(([key, , family]) => {
      const selected = draft.roles[key];
      const candidates = rows.filter((id) => id.toLowerCase().includes(family));
      return [
        key,
        selected === ""
          ? model
          : selected && rows.includes(selected)
            ? selected
            : recommendedModel("claude", candidates) || model,
      ];
    }),
  );
  const selected =
    tool === "claude"
      ? Array.from(new Set([model, ...Object.values(claudeRoles)]))
      : checked;
  return {
    rows,
    selected,
    limit,
    claudeRoles,
    primary,
    valid:
      selected.length > 0 &&
      selected.length <= limit &&
      selected.includes(primary) &&
      selected.every((id) => available.includes(id)),
  };
}

export function SetupModels({
  tool,
  models,
  model,
  draft,
  search,
  busy,
  loading,
  onSearch,
  onChange,
  onDefault,
  onRefresh,
}: {
  tool: SetupTool;
  models: string[];
  model: string;
  draft: ModelDraft;
  search: string;
  busy: boolean;
  loading: boolean;
  onSearch: (text: string) => void;
  onChange: (draft: ModelDraft) => void;
  onDefault: (model: string) => void;
  onRefresh: () => void;
}) {
  const { rows, selected, limit, claudeRoles } = modelChoice(
    tool,
    models,
    model,
    draft,
  );
  const buddy = tool === "workbuddy";
  const claude = tool === "claude";
  const missing = draft.previous.filter(
    (id) => !models.includes(id) && !draft.removed.includes(id),
  );
  const all = [...rows, ...missing];
  const visible = all.filter((id) =>
    id.toLowerCase().includes(search.trim().toLowerCase()),
  );
  const defaultLabel = tool === "opencode" ? "启动模型" : "默认模型";
  const checkbox = (id: string, enabled: boolean) => {
    onChange({
      ...draft,
      excluded: enabled
        ? draft.excluded.filter((m) => m !== id)
        : [...draft.excluded, id],
    });
  };
  return (
    <div className="setup-models">
      <div className="setup-row-title">
        <strong>
          {loading
            ? "正在读取模型…"
            : claude
              ? "模型分配"
              : "已选 " + selected.length + " / " + models.length + " 个模型"}
        </strong>
        {!claude && !!models.length && (
          <>
            <button
              type="button"
              disabled={busy || loading}
              onClick={() => {
                const choices = buddy
                  ? rows.slice(0, limit)
                  : [model, ...rows.filter((id) => id !== model)].slice(
                      0,
                      limit,
                    );
                onChange({
                  ...draft,
                  excluded: rows.filter((id) => !choices.includes(id)),
                });
              }}
            >
              {rows.length > limit ? "选前 " + limit + " 个" : "全选"}
            </button>
            <button
              type="button"
              disabled={busy || loading}
              onClick={() =>
                onChange({
                  ...draft,
                  excluded: rows.filter((id) => buddy || id !== model),
                })
              }
            >
              {buddy ? "清空" : "只选默认"}
            </button>
          </>
        )}
        {!!draft.removed.length && (
          <button
            type="button"
            disabled={busy || loading}
            onClick={() => onChange({ ...draft, removed: [] })}
          >
            恢复移除项
          </button>
        )}
        <button type="button" disabled={busy || loading} onClick={onRefresh}>
          <RefreshCw size={13} />
          {models.length ? "获取模型" : "重试"}
        </button>
      </div>
      {!loading && claude && !!rows.length && (
        <div className="setup-roles">
          {([["default", "默认模型", ""], ...roles] as const).map(
            ([key, label]) => (
              <label key={key}>
                {label}
                <select
                  disabled={busy}
                  value={
                    key === "default"
                      ? model
                      : draft.roles[key] === ""
                        ? ""
                        : claudeRoles[key]
                  }
                  onChange={(e) =>
                    key === "default"
                      ? onDefault(e.target.value)
                      : onChange({
                          ...draft,
                          roles: { ...draft.roles, [key]: e.target.value },
                        })
                  }
                >
                  {key !== "default" && <option value="">跟随默认模型</option>}
                  {rows.map((id) => (
                    <option value={id} key={id}>
                      {id}
                    </option>
                  ))}
                </select>
              </label>
            ),
          )}
        </div>
      )}
      {!loading && !claude && !!all.length && (
        <>
          <label className="setup-model-search">
            <Search size={15} />
            <input
              type="search"
              placeholder="搜索模型名称"
              aria-label="搜索模型"
              value={search}
              onChange={(e) => onSearch(e.target.value)}
            />
          </label>
          {visible.length === 0 && (
            <p role="status">没有匹配的模型，请更换关键词。</p>
          )}
          <div className="setup-model-list" role="group" aria-label="可用模型">
            {visible.map((id) => {
              const unavailable = missing.includes(id),
                current = !buddy && model === id;
              const checked = selected.includes(id);
              return (
                <div
                  key={id}
                  className="setup-model-item"
                  data-default={current}
                  data-missing={unavailable}
                >
                  <label title={id}>
                    <input
                      type="checkbox"
                      aria-label={id}
                      checked={checked}
                      disabled={
                        busy ||
                        unavailable ||
                        current ||
                        (!checked && selected.length >= limit)
                      }
                      onChange={(e) => checkbox(id, e.target.checked)}
                    />
                    <span>
                      {id}
                      {unavailable ? "（已不可用）" : ""}
                    </span>
                  </label>
                  {!buddy &&
                    (current ? (
                      <strong>{defaultLabel}</strong>
                    ) : (
                      <button
                        type="button"
                        disabled={busy || unavailable}
                        aria-label={"将 " + id + " 设为默认"}
                        onClick={() => {
                          checkbox(id, true);
                          onDefault(id);
                        }}
                      >
                        设为默认
                      </button>
                    ))}
                  <button
                    type="button"
                    title="从本次配置移除"
                    aria-label={"移除 " + id}
                    disabled={busy || current}
                    onClick={() =>
                      onChange({ ...draft, removed: [...draft.removed, id] })
                    }
                  >
                    <X size={14} />
                  </button>
                </div>
              );
            })}
          </div>
        </>
      )}
      {!loading && !!missing.length && (
        <p role="status" className="osir-muted">
          有 {missing.length} 个模型已不可用，本次保存将跳过这些模型。
        </p>
      )}
      {buddy && models.length > limit && (
        <p role="status" className="osir-muted">
          WorkBuddy 每次最多添加 50 个模型。
        </p>
      )}
    </div>
  );
}
