import { useEffect, useRef, useState } from "react";
import { useQuery } from "@tanstack/react-query";
import { invoke } from "@tauri-apps/api/core";
import { Button } from "@/components/ui/button";
import { Input, fieldClass } from "@/components/ui/input";
import { SegmentedControl } from "@/components/ui/segmented-control";
import { settingsApi } from "@/lib/api";
import { toast } from "@/lib/toast";
import { cn } from "@/lib/utils";

export type RelaySite = "agentrouter" | "anyrouter";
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

const SITES = {
  agentrouter: {
    label: "AgentRouter",
    home: "https://agentrouter.org/console/personal",
    token: "系统访问令牌",
    // Chrome 自动关联、领取、自动换签只有 AgentRouter 支持
    automated: true,
  },
  anyrouter: {
    label: "AnyRouter",
    home: "https://anyrouter.top/console/personal",
    token: "访问令牌",
    automated: false,
  },
} as const;

function validId(value: string) {
  return (
    /^\d+$/.test(value) &&
    Number.isSafeInteger(Number(value)) &&
    Number(value) > 0
  );
}
function imports(
  raw: string,
  token: string,
): Array<{ id: number; token: string }> {
  const input = raw.trim();
  if (!input) throw Error("请填写要导入的账号。");
  const rows: unknown = input.startsWith("[")
    ? JSON.parse(input)
    : input
        .split(/\r?\n/)
        .filter((line) => line.trim())
        .map((line) => {
          const [id, value, ...extra] = line.trim().split(/\s*[,，\t]\s*/);
          if (extra.length) throw Error(`每行需要两列：用户 ID、${token}。`);
          return { id, token: value };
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
      throw Error(`第 ${index + 1} 行缺少有效的用户 ID 或${token}。`);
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

const PILL =
  "inline-flex h-[18px] shrink-0 items-center rounded-full px-1.5 text-badge";
const PANEL = "space-y-2 rounded-control bg-subtle p-3";

/** 把刚登录的专用 Chrome 资料和账号关联起来：粘贴令牌，必要时补用户 ID */
function ConnectChromeAccount({
  site,
  ticket,
  busy,
  run,
  connected,
}: {
  site: RelaySite;
  ticket: string;
  busy: boolean;
  run: (work: () => Promise<void>) => Promise<void>;
  connected: (id: number) => void;
}) {
  const { token: tokenName, automated } = SITES[site];
  const [token, setToken] = useState("");
  const [id, setId] = useState("");
  // AgentRouter 先从页面读用户 ID，读不到再让用户填；AnyRouter 一开始就要填
  const [needId, setNeedId] = useState(!automated);
  const ready = !needId || validId(id.trim());
  const finish = (value: string) =>
    run(async () => {
      if (!ready) throw Error("请填写该 Chrome 窗口显示的用户 ID");
      try {
        const accountId = await invoke<number>("agentrouter_finish_login", {
          site,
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
    <div className="flex flex-wrap items-center gap-2">
      {needId && (
        <Input
          aria-label="个人设置页的用户 ID"
          placeholder="用户 ID"
          className="w-28"
          value={id}
          inputMode="numeric"
          disabled={busy}
          onChange={(e) => setId(e.target.value)}
        />
      )}
      <Input
        type="password"
        aria-label={tokenName}
        placeholder={`粘贴${tokenName}`}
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
          if (ready) void finish(value);
        }}
      />
      <Button
        type="button"
        size="sm"
        disabled={busy || !token.trim() || !ready}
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
        onClick={() =>
          void run(() =>
            invoke("agentrouter_manage", {
              site,
              action: { type: "abandon_login", ticket },
            }),
          )
        }
      >
        放弃
      </Button>
    </div>
  );
}

export function RelayAccounts({ site }: { site: RelaySite }) {
  const { label, home, token: tokenName, automated } = SITES[site];
  const manage = <T = void,>(type: string, args: Record<string, unknown>) =>
    invoke<T>("agentrouter_manage", { site, action: { type, ...args } });
  const query = useQuery({
    queryKey: ["relay-accounts", site],
    queryFn: () => invoke<State>("agentrouter_accounts", { site }),
    refetchInterval: 15000,
  });
  const [adding, setAdding] = useState<"chrome" | "paste" | null>(null);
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
    // 从专用 Chrome 切回来时刷新一次那个账号的余额
    const onFocus = () => {
      const id = refreshOnReturn.current;
      if (id === null) return;
      refreshOnReturn.current = null;
      void invoke("agentrouter_manage", {
        site,
        action: { type: "refresh", id },
      })
        .then(() => refetchAccounts())
        .catch((e) => setNotice(String(e)));
    };
    window.addEventListener("focus", onFocus);
    return () => window.removeEventListener("focus", onFocus);
  }, [refetchAccounts, site]);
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
  const total = accounts.reduce((sum, a) => sum + a.balance, 0);
  const pending = state?.pending_chrome;
  // 有待关联的 Chrome 窗口时一直显示添加面板，免得关联到一半找不到入口
  const addTab = adding ?? (pending || autoConnecting ? "chrome" : null);
  const toggleManage = (id: number) =>
    run(async () => {
      setName("");
      setSecret(null);
      setKeys([]);
      setConfirm(null);
      if (open === id) {
        setOpen(null);
        return;
      }
      setOpen(id);
      await reloadKeys(id);
    });
  const openChrome = (id: number | null) =>
    run(async () => {
      setAutoConnecting(automated && id === null);
      try {
        const connected = await invoke<number | null>("agentrouter_login", {
          site,
          id,
        });
        if (connected !== null) {
          setAdding(null);
          setNotice(
            `账号 #${connected} 已自动保存${tokenName}并关联 Chrome，可直接绑定 Key。`,
          );
        } else if (id !== null) {
          refreshOnReturn.current = id;
          setNotice("已打开此账号的专用 Chrome。");
        }
      } finally {
        setAutoConnecting(false);
      }
    });

  return (
    <section className="space-y-3 rounded-lg border border-border bg-surface p-4">
      <div className="flex flex-wrap items-center gap-2">
        <div className="mr-auto">
          <h3 className="font-semibold">{label}</h3>
          <p className="text-caption text-fg-2">
            {accounts.length
              ? `${accounts.length} 个账号 · 合计 $ ${money(total)}`
              : "多个账号按余额自动切换"}
          </p>
        </div>
        {accounts.length > 0 && (
          <Button
            type="button"
            size="sm"
            variant="quiet"
            disabled={busy}
            onClick={() => void run(() => refresh(accounts))}
          >
            刷新余额
          </Button>
        )}
        <Button
          type="button"
          size="sm"
          variant={addTab ? "neutral" : "solid"}
          disabled={!state}
          aria-expanded={!!addTab}
          onClick={() => {
            setAdding(addTab ? null : "chrome");
            setRaw("");
          }}
        >
          {addTab && !pending && !autoConnecting ? "收起" : "添加账号"}
        </Button>
      </div>

      {(notice || query.error || busy) && (
        <p
          role="status"
          className="whitespace-pre-line rounded-control bg-subtle px-3 py-2 text-caption text-fg-2"
        >
          {busy ? "正在处理…" : notice || String(query.error)}
        </p>
      )}

      {addTab && (
        <div className={PANEL}>
          <SegmentedControl
            aria-label="添加账号的方式"
            size="sm"
            value={addTab}
            onValueChange={setAdding}
            items={[
              { value: "chrome", label: "Chrome 登录" },
              { value: "paste", label: "粘贴令牌" },
            ]}
          />
          {addTab === "chrome" && (
            <>
              <p className="text-caption text-fg-2" aria-live="polite">
                {autoConnecting
                  ? "请在刚打开的 Chrome 窗口完成登录，并保持官网页面在前台。登录后会自动进入安全设置、生成系统访问令牌并关联账号；第三方授权由你确认。"
                  : automated
                    ? "每个账号使用一份独立的 Chrome 登录资料。登录后自动生成系统访问令牌并关联，无需复制粘贴。"
                    : `每个账号使用一份独立的 Chrome 登录资料。登录后在「个人设置 → 安全设置」创建${tokenName}，连同个人设置页显示的用户 ID 填到下方。`}
              </p>
              <div className="flex flex-wrap gap-2">
                <Button
                  type="button"
                  size="sm"
                  variant={pending && !automated ? "neutral" : "solid"}
                  disabled={busy}
                  onClick={() => void openChrome(null)}
                >
                  {autoConnecting
                    ? "等待登录并自动关联…"
                    : pending
                      ? "重新打开登录窗口"
                      : "打开 Chrome 登录"}
                </Button>
                {autoConnecting && (
                  <Button
                    type="button"
                    size="sm"
                    variant="quiet"
                    disabled={!pending}
                    onClick={() => {
                      if (!pending) return;
                      void manage("abandon_login", { ticket: pending })
                        .then(() => query.refetch())
                        .then(() => setNotice("已取消自动关联。"))
                        .catch((e) => setNotice(String(e)));
                    }}
                  >
                    取消自动关联
                  </Button>
                )}
              </div>
              {pending && !autoConnecting && (
                <>
                  {automated && (
                    <p className="text-caption text-fg-2">
                      自动关联未完成时，可在该窗口进入「个人设置 →
                      安全设置」，把系统访问令牌粘贴到下方。官网重新生成令牌会替换旧令牌。
                    </p>
                  )}
                  <ConnectChromeAccount
                    key={pending}
                    site={site}
                    ticket={pending}
                    busy={busy}
                    run={run}
                    connected={(id) => {
                      setAdding(null);
                      setNotice(`账号 #${id} 已关联刚才登录的 Chrome 资料。`);
                    }}
                  />
                </>
              )}
            </>
          )}
          {addTab === "paste" && (
            <>
              <p className="text-caption text-fg-2">
                每行一个账号，格式为「用户 ID,{tokenName}」，也可粘贴含
                id、token 的 JSON 数组。两项都在官网「个人设置」里。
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
              <div className="flex flex-wrap gap-2">
                <Button
                  type="button"
                  size="sm"
                  disabled={busy || !raw.trim()}
                  onClick={() =>
                    void run(async () => {
                      const rows = imports(raw, tokenName);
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
                        retryRows
                          .map((row) => `${row.id},${row.token}`)
                          .join("\n"),
                      );
                      if (!failed.length) setAdding(null);
                      setNotice(
                        [
                          `已导入 ${rows.length - failed.length} 个账号。`,
                          ...failed,
                        ].join("\n"),
                      );
                    })
                  }
                >
                  导入并核对
                </Button>
                <Button
                  type="button"
                  size="sm"
                  variant="quiet"
                  onClick={() =>
                    void settingsApi
                      .openExternal(home)
                      .catch((e) => setNotice(String(e)))
                  }
                >
                  用默认浏览器打开官网
                </Button>
              </div>
            </>
          )}
        </div>
      )}

      {accounts.map((a) => {
        const active = state?.active === a.id;
        return (
          <div className="rounded-control border border-border" key={a.id}>
            <div className="flex flex-wrap items-center gap-2 p-3 text-body">
              <strong>{a.name}</strong>
              <span className="text-caption text-fg-2">#{a.id}</span>
              <span
                className={cn(
                  PILL,
                  active
                    ? "bg-success-soft text-success-text"
                    : "bg-subtle text-fg-2",
                )}
              >
                {active ? "当前" : a.key_id != null ? "候选" : "未绑定 Key"}
              </span>
              <span
                className={cn(
                  "ml-auto tabular-nums",
                  a.balance <= 0 && "text-danger-text",
                )}
                title={`更新于 ${new Date(a.updated * 1000).toLocaleString()}`}
              >
                $ {money(a.balance)}
              </span>
              <div className="flex flex-wrap gap-1">
                {automated && (
                  <Button
                    type="button"
                    size="sm"
                    variant="neutral"
                    disabled={busy || !a.claimLogin}
                    title={
                      a.claimLogin
                        ? "在此账号的专用 Chrome 窗口中登录领取"
                        : "先在「管理」里选择登录方式"
                    }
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
                )}
                {a.key_id != null && !active && (
                  <Button
                    type="button"
                    size="sm"
                    variant="neutral"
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
                <Button
                  type="button"
                  variant="quiet"
                  size="sm"
                  disabled={busy}
                  aria-expanded={open === a.id}
                  onClick={() => void toggleManage(a.id)}
                >
                  {open === a.id ? "收起" : "管理"}
                </Button>
              </div>
            </div>
            {open === a.id && (
              <div className="space-y-3 border-t border-border p-3">
                <div className="space-y-2">
                  <h4 className="text-caption font-semibold text-fg-2">
                    API Key
                  </h4>
                  {keys.map((k) => (
                    <div
                      key={k.id}
                      className="flex flex-wrap items-center gap-1 text-caption"
                    >
                      <span className="mr-auto flex flex-wrap items-center gap-2">
                        <span className="text-body">{k.name}</span>
                        {a.key_id === k.id && (
                          <span
                            className={cn(
                              PILL,
                              "bg-success-soft text-success-text",
                            )}
                          >
                            已绑定
                          </span>
                        )}
                        <span className="text-fg-2">
                          {k.status === 1 ? "已启用" : "已停用"} ·{" "}
                          {k.unlimited_quota ? "无限额度" : "有限额度"}
                          {k.expired_time === -1 ? " · 永不过期" : ""}
                        </span>
                      </span>
                      {a.key_id !== k.id && (
                        <Button
                          type="button"
                          size="sm"
                          variant="neutral"
                          disabled={busy || k.status !== 1}
                          onClick={() =>
                            void run(() =>
                              manage("bind", { id: a.id, key_id: k.id }),
                            )
                          }
                        >
                          绑定
                        </Button>
                      )}
                      <Button
                        type="button"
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
                        <code className="w-full select-all break-all">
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
                      variant="neutral"
                      disabled={busy || !name.trim()}
                      title="无限额度、永不过期，模型和 IP 均不设限"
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
                </div>
                <div className="space-y-2">
                  <h4 className="text-caption font-semibold text-fg-2">账号</h4>
                  <div className="flex flex-wrap items-center gap-1">
                    <Button
                      type="button"
                      size="sm"
                      variant="neutral"
                      disabled={busy}
                      onClick={() => void run(() => refresh([a]))}
                    >
                      刷新余额
                    </Button>
                    <Button
                      type="button"
                      size="sm"
                      variant="neutral"
                      disabled={busy}
                      title="用此账号的专用登录资料打开官网"
                      onClick={() => void openChrome(a.id)}
                    >
                      打开专用 Chrome
                    </Button>
                    {automated && !a.namedLogin && (
                      <select
                        className={fieldClass + " h-control-sm !w-auto"}
                        aria-label={`${a.name} 的登录方式`}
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
                    {automated && (
                      <Button
                        type="button"
                        size="sm"
                        variant="neutral"
                        disabled={busy || !a.claimLogin}
                        title="令牌过期后，打开专用 Chrome 自动生成并保存新的系统访问令牌"
                        onClick={() =>
                          void run(async () => {
                            setTokenAccount(a.id);
                            refreshOnReturn.current = null;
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
                    )}
                    {a.key_id != null && (
                      <Button
                        type="button"
                        size="sm"
                        variant="quiet"
                        disabled={busy}
                        title="解除 Key 绑定，此账号不再参与自动切换"
                        onClick={() =>
                          void run(() => manage("unbind", { id: a.id }))
                        }
                      >
                        退出调度
                      </Button>
                    )}
                    <Button
                      type="button"
                      variant="quiet"
                      size="sm"
                      className="text-danger-text"
                      disabled={busy}
                      onClick={() =>
                        setConfirm({ type: "remove", id: a.id, label: a.name })
                      }
                    >
                      移除账号
                    </Button>
                  </div>
                </div>
                {confirm?.id === a.id && (
                  <div
                    role="alert"
                    className="flex flex-wrap items-center gap-2 rounded-control bg-danger-soft px-3 py-2 text-body"
                  >
                    <span className="mr-auto">
                      {confirm.type === "delete"
                        ? `从官网永久删除 Key「${confirm.label}」？`
                        : `从本机移除「${confirm.label}」？专用 Chrome 登录资料会保留。`}
                    </span>
                    <Button
                      type="button"
                      size="sm"
                      variant="destructive"
                      disabled={busy}
                      onClick={() =>
                        void run(async () => {
                          const c = confirm;
                          setConfirm(null);
                          await manage(c.type, { id: c.id, key_id: c.key_id });
                          setSecret(null);
                          if (c.type === "delete") await reloadKeys(c.id);
                          else setOpen(null);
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
              </div>
            )}
          </div>
        );
      })}

      <details className="text-caption text-fg-2">
        <summary className="cursor-pointer select-none">使用说明</summary>
        <ul className="mt-2 list-disc space-y-1 pl-5">
          <li>
            在供应商里勾选「按账号余额自动切换 {label}{" "}
            账号」后，请求使用「当前」账号绑定的 Key。
          </li>
          <li>
            每个账号绑定一把 Key 即成为候选。上游返回账号额度不足时，按用户 ID
            顺序查询候选账号的余额，切换后重试当前请求。
          </li>
          {automated ? (
            <>
              <li>
                「领取」会打开该账号的专用
                Chrome，已登录时先自动退出，再按账号名前缀选择 GitHub 或 LinuxDO
                登录。请保持该窗口在前台，第三方授权由你确认，切回后自动刷新余额。
              </li>
              <li>
                系统访问令牌每 2 小时自动换签。换签失效后，在「管理」里点「获取
                token」重新生成。
              </li>
            </>
          ) : (
            <li>
              {tokenName}
              在官网创建时设定有效期和权限，需包含读取账号信息和管理令牌的权限。过期后重新创建，再用「粘贴令牌」按同一用户
              ID 导入即可替换。
            </li>
          )}
        </ul>
      </details>
    </section>
  );
}

export const AgentRouterAccounts = () => <RelayAccounts site="agentrouter" />;
export const AnyRouterAccounts = () => <RelayAccounts site="anyrouter" />;
