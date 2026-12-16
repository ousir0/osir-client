import { useEffect, useId, useRef, useState } from "react";
import { useQuery } from "@tanstack/react-query";
import { invoke } from "@tauri-apps/api/core";
import { Play } from "lucide-react";
import { useAccountResource, useAccountSession } from "./accountApi";
import { connectionError } from "./errors";
import "./workbuddy-models.css";

type KeyPage = {
  total: number;
  items: { id: number; name: string; masked_key: string; status: string }[];
};

export function AntigravitySetup({
  onBusyChange,
}: {
  onBusyChange: (busy: boolean) => void;
}) {
  const session = useAccountSession();
  return (
    <AntigravityForm
      key={session.data?.generation}
      generation={session.data?.connected ? session.data.generation : undefined}
      onBusyChange={onBusyChange}
    />
  );
}

function AntigravityForm({
  generation,
  onBusyChange,
}: {
  generation?: number;
  onBusyChange: (busy: boolean) => void;
}) {
  const label = useId();
  const [page, setPage] = useState(1);
  const [keyId, setKeyId] = useState<number>();
  const [selected, setSelected] = useState<string[]>([]);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState("");
  const [opened, setOpened] = useState(false);
  const launchLock = useRef(false);
  const keys = useAccountResource<KeyPage>(
    "keys",
    { page, page_size: 20 },
    generation !== undefined,
  );
  const catalog = useQuery({
    queryKey: ["osir", "antigravity", "models", generation, keyId],
    enabled: generation !== undefined && keyId !== undefined,
    retry: false,
    queryFn: async () => {
      const reply = await invoke<{
        generation: number;
        models: { id: string }[];
      }>("osir_account_key_models", { keyId, generation });
      if (reply.generation !== generation)
        throw new Error("账户已切换，请重新选择密钥");
      return reply.models.map(({ id }) => id).filter((id) => !/[,\s]/.test(id));
    },
  });
  const modelIds = selected.filter((id) => catalog.data?.includes(id));

  useEffect(() => {
    onBusyChange(busy);
    return () => {
      if (busy) onBusyChange(false);
    };
  }, [busy, onBusyChange]);

  async function launch() {
    if (
      launchLock.current ||
      generation === undefined ||
      !keyId ||
      !modelIds.length
    )
      return;
    launchLock.current = true;
    setBusy(true);
    setOpened(false);
    setError("");
    try {
      await invoke("osir_launch_antigravity", { generation, keyId, modelIds });
      setOpened(true);
    } catch (e) {
      setError(connectionError(e));
    } finally {
      launchLock.current = false;
      setBusy(false);
    }
  }

  return (
    <section className="osir-workbuddy-models" aria-labelledby={label}>
      <header>
        <h3 id={label}>Google Antigravity App</h3>
      </header>
      <p>安装 macOS 版 2.15.0 或更高版本后，从这里打开并使用 OSIRAPI 模型。</p>
      {generation === undefined ? (
        <p>请先登录 OSIRAPI 账户。</p>
      ) : (
        <>
          <label htmlFor={`${label}-key`}>账户密钥</label>
          <select
            id={`${label}-key`}
            value={keyId ?? ""}
            disabled={busy || keys.isFetching}
            onChange={(event) => {
              setKeyId(Number(event.target.value) || undefined);
              setSelected([]);
              setOpened(false);
              setError("");
            }}
          >
            <option value="">请选择已有密钥</option>
            {keys.data?.data.items.map((key) => (
              <option
                key={key.id}
                value={key.id}
                disabled={key.status !== "active"}
              >
                {key.name} · {key.masked_key}
              </option>
            ))}
          </select>
          {keys.isFetching && <p role="status">正在读取账户密钥…</p>}
          {keys.isError && (
            <button disabled={busy} onClick={() => void keys.refetch()}>
              重新读取密钥
            </button>
          )}
          {keys.data?.data.total === 0 && <p>请先在密钥管理中创建密钥。</p>}
          {(page > 1 || (keys.data?.data.total ?? 0) > page * 20) && (
            <div className="osir-workbuddy-pages">
              <button
                disabled={busy || !!keyId || page === 1}
                onClick={() => setPage(page - 1)}
              >
                上一页
              </button>
              <span>第 {page} 页</span>
              <button
                disabled={
                  busy || !!keyId || (keys.data?.data.total ?? 0) <= page * 20
                }
                onClick={() => setPage(page + 1)}
              >
                下一页
              </button>
            </div>
          )}
          {catalog.isFetching && <p role="status">正在读取模型…</p>}
          {catalog.isError && (
            <>
              <p role="alert">{connectionError(catalog.error)}</p>
              <button disabled={busy} onClick={() => void catalog.refetch()}>
                重新读取模型
              </button>
            </>
          )}
          {catalog.data && (
            <fieldset disabled={busy}>
              <legend>选择模型</legend>
              {catalog.data.length === 0 && <p>此密钥当前没有可用模型。</p>}
              <div className="osir-workbuddy-model-options">
                {catalog.data.map((id) => (
                  <label key={id}>
                    <input
                      type="checkbox"
                      checked={selected.includes(id)}
                      onChange={(event) => {
                        const checked = event.target.checked;
                        setSelected((current) =>
                          checked
                            ? [...current, id]
                            : current.filter((item) => item !== id),
                        );
                        setOpened(false);
                        setError("");
                      }}
                    />
                    <span>{id}</span>
                  </label>
                ))}
              </div>
            </fieldset>
          )}
          <div className="osir-workbuddy-actions">
            <button
              className="osir-primary"
              disabled={
                busy ||
                catalog.isFetching ||
                catalog.isError ||
                !modelIds.length
              }
              onClick={() => void launch()}
            >
              <Play size={14} /> {busy ? "正在打开…" : "使用所选模型打开"}
            </button>
          </div>
          {error && <p role="alert">{error}</p>}
          {opened && (
            <p role="status">Antigravity App 已启动，请在应用内选择模型。</p>
          )}
        </>
      )}
    </section>
  );
}
