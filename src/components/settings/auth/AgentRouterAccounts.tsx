import { useEffect, useRef, useState } from "react";
import { useQuery } from "@tanstack/react-query";
import { invoke } from "@tauri-apps/api/core";
import { Button } from "@/components/ui/button";
import { Input, fieldClass } from "@/components/ui/input";
import { settingsApi } from "@/lib/api";
import { toast } from "@/lib/toast";

type LoginProvider = "github" | "linuxdo";
interface Account {
  id: number;
  name: string;
  balance: number;
  updated: number;
  key_id: number | null;
  login?: LoginProvider;
}
interface State {
  accounts: Record<string, Account>;
  pending_chrome?: string;
  named_logins: Partial<Record<string, LoginProvider>>;
  active: number | null;
}
interface Key {
  id: number;
  name: string;
  status: number;
  expired_time: number;
  unlimited_quota: boolean;
}

function manage<T = void>(type: string, args: Record<string, unknown>) {
  return invoke<T>("agentrouter_manage", { action: { type, ...args } });
}
function validId(value: string) {
  return (
    /^\d+$/.test(value) &&
    Number.isSafeInteger(Number(value)) &&
    Number(value) > 0
  );
}
function imports(raw: string): Array<{ id: number; token: string }> {
  const input = raw.trim();
  if (!input) throw Error("请填写要导入的账号。");
  const rows: unknown = input.startsWith("[")
    ? JSON.parse(input)
    : input
        .split(/\r?\n/)
        .filter((line) => line.trim())
        .map((line) => {
          const [id, token, ...extra] = line.trim().split(/\s*[,，\t]\s*/);
          if (extra.length) throw Error("每行需要两列：用户 ID、系统令牌。");
          return { id, token };
        });
  if (!Array.isArray(rows) || !rows.length) throw Error("请提供账号列表。");
  const seen = new Set<number>();
  return rows.map((row, index) => {
    if (
      !row ||
      !validId(String(row.id)) ||
      typeof row.token !== "string" ||
      !row.token.trim()
    )
      throw Error(`第 ${index + 1} 行缺少有效的用户 ID 或系统令牌。`);
    const id = Number(row.id);
    if (seen.has(id)) throw Error(`用户 ID ${id} 重复。`);
    seen.add(id);
    return { id, token: row.token.trim() };
  });
}
const money = (value: number) =>
  value.toLocaleString(undefined, {
    minimumFractionDigits: 2,
    maximumFractionDigits: 4,
  });
const load = () => invoke<State>("agentrouter_accounts");
const small = "h-control-sm px-2";

function ConnectChromeAccount({
  ticket,
  busy,
  run,
  connected,
}: {
  ticket: string;
  busy: boolean;
  run: (work: () => Promise<void>) => Promise<void>;
  connected: (id: number) => void;
}) {
  const [token, setToken] = useState("");
  const [id, setId] = useState("");
  const [needId, setNeedId] = useState(false);
  const finish = (value: string) =>
    run(async () => {
      if (needId && !validId(id.trim()))
        throw Error("请填写该 Chrome 窗口显示的用户 ID");
      try {
        const accountId = await invoke<number>("agentrouter_finish_login", {
          ticket,
          token: value.trim(),
          id: needId ? Number(id.trim()) : null,
        });
        setToken("");
        connected(accountId);
      } catch (e) {
        setNeedId(true);
        throw e;
      }
    });
  return (
    <div className="space-y-2 rounded-control border border-border p-3">
      <p className="text-caption text-fg-2">
        若自动关联未完成，可在刚打开的 Chrome 中进入「个人设置 →
        安全设置」，将系统访问令牌粘贴到下方手动关联。官网重新生成令牌会替换旧令牌。
      </p>
      {needId && (
        <Input
          aria-label="个人设置页的用户 ID"
          placeholder="个人设置页显示的用户 ID"
          value={id}
          inputMode="numeric"
          onChange={(e) => setId(e.target.value)}
        />
      )}
      <div className="flex flex-wrap items-center gap-2">
        <Input
          type="password"
          aria-label="系统访问令牌"
          placeholder="粘贴系统访问令牌，自动导入"
          autoComplete="off"
          className="min-w-44 flex-1"
          value={token}
          disabled={busy}
          onChange={(e) => setToken(e.target.value)}
          onPaste={(e) => {
            const value = e.clipboardData.getData("text").trim();
            if (!value) return;
            e.preventDefault();
            setToken(value);
            if (!needId || validId(id.trim())) void finish(value);
          }}
        />
        <Button
          type="button"
          size="sm"
          disabled={busy || !token.trim() || (needId && !validId(id.trim()))}
          onClick={() => void finish(token)}
        >
          核对并关联
        </Button>
        <Button
          type="button"
          size="sm"
          variant="quiet"
          disabled={busy}
          title="下次新账号登录将使用新的 Chrome 资料"
          onClick={() => void run(() => manage("abandon_login", { ticket }))}
        >
          放弃关联
        </Button>
      </div>
    </div>
  );
}

export function AgentRouterAccounts() {
  const query = useQuery({
    queryKey: ["agentrouter-accounts"],
    queryFn: load,
    refetchInterval: 15000,
  });
  const [showImport, setShowImport] = useState(false);
  const [chromeAccount, setChromeAccount] = useState("");
  const [raw, setRaw] = useState("");
  const [busy, setBusy] = useState(false);
  const [notice, setNotice] = useState("");
  const [autoConnecting, setAutoConnecting] = useState(false);
  const [loginChoices, setLoginChoices] = useState<
    Record<number, LoginProvider>
  >({});
  const [openingAccount, setOpeningAccount] = useState<number | null>(null);
  const [tokenAccount, setTokenAccount] = useState<number | null>(null);
  const refreshOnReturn = useRef<number | null>(null);
  const refetchAccounts = query.refetch;
  useEffect(() => {
    const onFocus = () => {
      const id = refreshOnReturn.current;
      if (id === null) return;
      refreshOnReturn.current = null;
      void manage("refresh", { id })
        .then(() => refetchAccounts())
        .catch((e) => setNotice(String(e)));
    };
    window.addEventListener("focus", onFocus);
    return () => window.removeEventListener("focus", onFocus);
  }, [refetchAccounts]);
  const [open, setOpen] = useState<number | null>(null);
  const [keys, setKeys] = useState<Key[]>([]);
  const [secret, setSecret] = useState<{ id: number; text: string } | null>(
    null,
  );
  const [name, setName] = useState("");
  const [confirm, setConfirm] = useState<{
    type: "delete" | "remove";
    id: number;
    key_id?: number;
    label: string;
  } | null>(null);
  const state = query.data;
  const run = async (work: () => Promise<void>) => {
    setBusy(true);
    setNotice("");
    try {
      await work();
    } catch (error) {
      setNotice(String(error));
    } finally {
      await query.refetch();
      setBusy(false);
    }
  };
  const reloadKeys = async (id: number) => {
    setSecret(null);
    setKeys([]);
    setKeys(await manage<Key[]>("keys", { id }));
  };
  const accounts = Object.values(state?.accounts ?? {}).map((account) => {
    const namedLogin = state?.named_logins[account.id];
    return {
      ...account,
      namedLogin,
      claimLogin: namedLogin ?? loginChoices[account.id] ?? account.login,
    };
  });
  const refresh = async (rows: Account[]) => {
    const failed: string[] = [];
    for (const { id, name } of rows) {
      try {
        await manage("refresh", { id });
      } catch (e) {
        failed.push(`${name} (#${id})：${String(e)}`);
      }
    }
    if (failed.length) setNotice(failed.join("\n"));
  };
  return (
    <section className="space-y-3 rounded-lg border border-border bg-surface p-4">
      <div className="flex flex-wrap items-center gap-2">
        <h3 className="mr-auto font-semibold">AgentRouter</h3>
        {accounts.length > 0 && (
          <select
            className={fieldClass + " h-control-sm !w-auto max-w-48"}
            value={chromeAccount}
            disabled={busy}
            aria-label="Chrome 登录账号"
            onChange={(e) => setChromeAccount(e.target.value)}
          >
            <option value="">
              {state?.pending_chrome ? "新账号（待关联）" : "新账号"}
            </option>
            {accounts.map((a) => (
              <option key={a.id} value={a.id}>
                {a.name} (#{a.id})
              </option>
            ))}
          </select>
        )}
        <Button
          type="button"
          size="sm"
          variant="neutral"
          disabled={busy || !state}
          onClick={() =>
            void run(async () => {
              const id = chromeAccount ? Number(chromeAccount) : null;
              setShowImport(false);
              setAutoConnecting(id === null);
              try {
                const connected = await invoke<number | null>(
                  "agentrouter_login",
                  { id },
                );
                if (connected !== null) {
                  setChromeAccount(String(connected));
                  setNotice(
                    `账号 #${connected} 已自动保存系统访问令牌并关联 Chrome，可直接查看余额和管理 Key。`,
                  );
                } else {
                  refreshOnReturn.current = id;
                  setNotice(
                    "已打开此账号的专用 Chrome，领取时将复用同一份登录资料。",
                  );
                }
              } finally {
                setAutoConnecting(false);
              }
            })
          }
        >
          {autoConnecting ? "等待登录并自动关联…" : "用 Chrome 登录"}
        </Button>
        <Button
          type="button"
          size="sm"
          variant="neutral"
          onClick={() =>
            void settingsApi
              .openExternal("https://agentrouter.org/console/personal")
              .catch((e) => setNotice(String(e)))
          }
        >
          用默认浏览器打开官网
        </Button>
        <Button
          type="button"
          size="sm"
          variant="neutral"
          disabled={busy}
          onClick={() => {
            setShowImport(!showImport);
            setRaw("");
          }}
        >
          导入账号
        </Button>
        <Button
          type="button"
          size="sm"
          variant="neutral"
          disabled={busy || !accounts.length}
          onClick={() => void run(() => refresh(accounts))}
        >
          刷新全部余额
        </Button>
      </div>
      {autoConnecting && (
        <div
          className="space-y-2 rounded-control border border-border p-3"
          aria-live="polite"
        >
          <p className="text-caption text-fg-2">
            请在本次 Chrome
            窗口的原标签页或新标签页完成登录，并保持已登录的官网页面在前台。登录成功后会自动进入安全设置、生成系统访问令牌并关联账号，无需复制粘贴。第三方授权由你确认。
          </p>
          <Button
            type="button"
            size="sm"
            variant="quiet"
            disabled={!state?.pending_chrome}
            onClick={() => {
              const ticket = state?.pending_chrome;
              if (!ticket) return;
              void manage("abandon_login", { ticket })
                .then(() => query.refetch())
                .then(() => setNotice("已取消自动关联。"))
                .catch((e) => setNotice(String(e)));
            }}
          >
            取消自动关联
          </Button>
        </div>
      )}
      {state?.pending_chrome &&
        !chromeAccount &&
        !showImport &&
        !autoConnecting && (
          <ConnectChromeAccount
            key={state.pending_chrome}
            ticket={state.pending_chrome}
            busy={busy}
            run={run}
            connected={(id) => {
              setChromeAccount(String(id));
              setNotice(
                `账号 #${id} 已导入，领取时会复用刚才登录的 Chrome 资料。`,
              );
            }}
          />
        )}
      {showImport && (
        <div className="space-y-2">
          <p className="text-caption text-fg-2">
            在官网用 GitHub 或 LinuxDO 登录，从个人设置复制用户 ID
            和系统令牌。每行输入「用户 ID,系统令牌」，也可粘贴含 id、token 的
            JSON 数组。
          </p>
          <textarea
            aria-label="待导入账号"
            className={fieldClass + " py-2"}
            rows={3}
            spellCheck={false}
            autoComplete="off"
            value={raw}
            onChange={(e) => setRaw(e.target.value)}
          />
          <Button
            type="button"
            size="sm"
            disabled={busy || !raw.trim()}
            onClick={() =>
              void run(async () => {
                const rows = imports(raw);
                const failed = [];
                const retryRows = [];
                for (const row of rows) {
                  try {
                    await manage("import", row);
                  } catch (e) {
                    failed.push(`#${row.id}：${String(e)}`);
                    retryRows.push(row);
                  }
                }
                setRaw(
                  retryRows.map((row) => `${row.id},${row.token}`).join("\n"),
                );
                setShowImport(!!failed.length);
                setNotice(
                  [
                    `已导入 ${rows.length - failed.length} 个账号。`,
                    ...failed,
                  ].join("\n"),
                );
              })
            }
          >
            导入并核对账号
          </Button>
        </div>
      )}
      {state && accounts.length === 0 && (
        <p className="text-caption text-fg-2">
          导入账号后可查看余额，并选择供 Codex 聚合模式使用的账号和 Key。
        </p>
      )}
      {accounts.length > 0 && (
        <p className="text-caption text-fg-2">
          点击「领取」会打开该账号的专用 Chrome 窗口，按账号名前缀选择 GitHub 或
          LinuxDO。若已登录，程序会在本次打开的标签页自动退出，再选择登录方式。请保持该窗口在前台；第三方要求授权时仍需确认。授权后切回即可刷新余额。
        </p>
      )}
      {accounts.length > 0 && (
        <p className="text-caption text-fg-2">
          系统访问令牌过期后，点击「获取 token」会打开账号专用
          Chrome，自动进入安全设置并生成、保存新令牌。请保持该窗口在前台，按提示完成第三方授权。
        </p>
      )}
      {accounts.length > 0 && (
        <p className="text-caption text-fg-2">
          每个账号绑定一把 Key 后即可参与调度。上游返回账号额度不足时，按用户 ID
          顺序查候选账号的余额，切换后重试当前请求。
        </p>
      )}
      {accounts.map((a) => (
        <div
          className="space-y-2 rounded-control border border-border p-3"
          key={a.id}
        >
          <div className="flex flex-wrap items-center gap-2 text-body">
            <strong>{a.name}</strong>
            <span className="text-fg-2">#{a.id}</span>
            {state?.active === a.id && <span>当前账号</span>}
            {a.key_id != null && state?.active !== a.id && (
              <span>候选账号</span>
            )}
            <span title={new Date(a.updated * 1000).toLocaleString()}>
              $ {money(a.balance)}
            </span>
            {a.balance <= 0 && (
              <span className="text-danger">上次余额为零</span>
            )}
            <div className="ml-auto flex flex-wrap gap-1">
              {!a.namedLogin && (
                <select
                  className={fieldClass + " h-control-sm w-auto"}
                  aria-label={`${a.name} 的领取登录方式`}
                  disabled={busy}
                  value={a.claimLogin ?? ""}
                  onChange={(e) =>
                    setLoginChoices((choices) => ({
                      ...choices,
                      [a.id]: e.target.value as LoginProvider,
                    }))
                  }
                >
                  <option value="" disabled>
                    登录方式
                  </option>
                  <option value="github">GitHub</option>
                  <option value="linuxdo">LinuxDO</option>
                </select>
              )}
              <Button
                type="button"
                size="sm"
                variant="neutral"
                disabled={busy || !a.claimLogin}
                title="在此账号的专用 Chrome 窗口中登录领取"
                onClick={() =>
                  void run(async () => {
                    setOpeningAccount(a.id);
                    refreshOnReturn.current = a.id;
                    try {
                      await invoke("agentrouter_start_claim_login", {
                        id: a.id,
                        login: a.namedLogin ? null : a.claimLogin,
                      });
                      setNotice(
                        `已在 ${a.name} 的专用 Chrome 中选择登录方式。如第三方要求授权，请在该窗口确认。到账结果以官网提示为准。`,
                      );
                    } finally {
                      setOpeningAccount(null);
                    }
                  })
                }
              >
                {openingAccount === a.id ? "等待登录…" : "领取"}
              </Button>
              <Button
                type="button"
                size="sm"
                variant="neutral"
                disabled={busy || !a.claimLogin}
                title="打开此账号的专用 Chrome，自动生成并保存新系统访问令牌"
                onClick={() =>
                  void run(async () => {
                    setTokenAccount(a.id);
                    refreshOnReturn.current = null;
                    setNotice("");
                    try {
                      await invoke<number>("agentrouter_get_token", {
                        id: a.id,
                        login: a.namedLogin ? null : a.claimLogin,
                      });
                      setNotice(
                        `${a.name} (#${a.id}) 已获取并保存新系统访问令牌，自动换签已恢复。`,
                      );
                    } finally {
                      setTokenAccount(null);
                    }
                  })
                }
              >
                {tokenAccount === a.id ? "正在获取…" : "获取 token"}
              </Button>
              <Button
                type="button"
                variant="quiet"
                size="sm"
                disabled={busy}
                onClick={() => void run(() => refresh([a]))}
              >
                刷新
              </Button>
              <Button
                type="button"
                variant="quiet"
                size="sm"
                disabled={busy}
                onClick={() =>
                  void run(async () => {
                    setName("");
                    setSecret(null);
                    setKeys([]);
                    setConfirm(null);
                    if (open === a.id) {
                      setOpen(null);
                      return;
                    }
                    setOpen(a.id);
                    await reloadKeys(a.id);
                  })
                }
              >
                {open === a.id ? "收起" : "管理 Key"}
              </Button>
              {a.key_id != null && state?.active !== a.id && (
                <Button
                  type="button"
                  size="sm"
                  disabled={busy}
                  onClick={() =>
                    void run(() =>
                      manage("select", { id: a.id, key_id: a.key_id }),
                    )
                  }
                >
                  切到此账号
                </Button>
              )}
              {a.key_id != null && (
                <Button
                  type="button"
                  size="sm"
                  variant="quiet"
                  disabled={busy}
                  onClick={() => void run(() => manage("unbind", { id: a.id }))}
                >
                  退出调度
                </Button>
              )}
              <Button
                type="button"
                variant="quiet"
                size="sm"
                disabled={busy}
                onClick={() =>
                  setConfirm({ type: "remove", id: a.id, label: a.name })
                }
              >
                移除
              </Button>
            </div>
          </div>
          {open === a.id && (
            <div className="space-y-2 border-t border-border pt-2">
              {keys.map((k) => (
                <div
                  key={k.id}
                  className="flex flex-wrap items-center gap-2 text-caption"
                >
                  <span className="mr-auto">
                    {k.name} · {k.status === 1 ? "已启用" : "已停用"} ·{" "}
                    {k.unlimited_quota ? "无限额度" : "有限额度"}
                    {k.expired_time === -1 ? " · 永不过期" : ""}
                    {a.key_id === k.id ? " · 已绑定" : ""}
                  </span>
                  <Button
                    type="button"
                    className={small}
                    size="sm"
                    variant="quiet"
                    disabled={busy}
                    onClick={() =>
                      void run(async () => {
                        setSecret(
                          secret?.id === k.id
                            ? null
                            : {
                                id: k.id,
                                text: await manage<string>("reveal", {
                                  id: a.id,
                                  key_id: k.id,
                                }),
                              },
                        );
                      })
                    }
                  >
                    {secret?.id === k.id ? "隐藏" : "显示"}
                  </Button>
                  <Button
                    type="button"
                    size="sm"
                    variant="quiet"
                    disabled={busy}
                    onClick={() =>
                      void run(async () => {
                        const key = await manage<string>("reveal", {
                          id: a.id,
                          key_id: k.id,
                        });
                        await navigator.clipboard.writeText(key);
                        toast.success("已复制 API Key");
                      })
                    }
                  >
                    复制
                  </Button>
                  <Button
                    type="button"
                    size="sm"
                    variant="neutral"
                    disabled={busy || k.status !== 1}
                    onClick={() =>
                      void run(() => manage("bind", { id: a.id, key_id: k.id }))
                    }
                  >
                    绑定此 Key 参与调度
                  </Button>
                  <Button
                    type="button"
                    size="sm"
                    variant="quiet"
                    disabled={busy}
                    onClick={() =>
                      setConfirm({
                        type: "delete",
                        id: a.id,
                        key_id: k.id,
                        label: k.name,
                      })
                    }
                  >
                    删除
                  </Button>
                  {secret?.id === k.id && (
                    <code className="w-full break-all select-all">
                      {secret.text}
                    </code>
                  )}
                </div>
              ))}
              <div className="flex items-center gap-2">
                <Input
                  maxLength={30}
                  value={name}
                  placeholder="新 Key 名称"
                  aria-label="新 Key 名称"
                  onChange={(e) => setName(e.target.value)}
                />
                <Button
                  type="button"
                  size="sm"
                  disabled={busy || !name.trim()}
                  onClick={() =>
                    void run(async () => {
                      await manage("create", { id: a.id, name });
                      setName("");
                      toast.success("已创建 Key");
                      await reloadKeys(a.id);
                    })
                  }
                >
                  新建 Key
                </Button>
              </div>
              <p className="text-caption text-fg-2">
                新 Key 默认无限额度、永不过期，模型和 IP 均不设限。
              </p>
            </div>
          )}
        </div>
      ))}
      {confirm && (
        <div
          role="alert"
          className="flex flex-wrap items-center gap-2 text-body"
        >
          {confirm.type === "delete"
            ? `从官网永久删除 Key「${confirm.label}」？`
            : `从本机账号列表移除「${confirm.label}」？专用 Chrome 登录资料保留，重新导入相同 ID 时可继续使用。`}
          <Button
            type="button"
            size="sm"
            disabled={busy}
            onClick={() =>
              void run(async () => {
                const c = confirm;
                setConfirm(null);
                await manage(c.type, { id: c.id, key_id: c.key_id });
                setSecret(null);
                if (c.type === "delete" && open === c.id)
                  await reloadKeys(c.id);
                if (c.type === "remove" && open === c.id) setOpen(null);
              })
            }
          >
            确认
          </Button>
          <Button
            type="button"
            size="sm"
            variant="neutral"
            disabled={busy}
            onClick={() => setConfirm(null)}
          >
            取消
          </Button>
        </div>
      )}
      {(notice || query.error || busy) && (
        <p role="status" className="whitespace-pre-line text-caption text-fg-2">
          {busy ? "正在处理…" : notice || String(query.error)}
        </p>
      )}
    </section>
  );
}
