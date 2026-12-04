const RELAYS = [
  {
    label: "AgentRouter",
    key: "ccswitch-agentrouter-active",
    site: /^https:\/\/agentrouter\.org(?::443)?(?:\/|$)/i,
  },
  {
    label: "AnyRouter",
    key: "ccswitch-anyrouter-active",
    site: /^https:\/\/anyrouter\.top(?::443)?(?:\/|$)/i,
  },
];

/** API Key 是「跟随授权中心当前账号」的占位值时，表单不再显示 Key 输入框 */
export const isRelayAccountKey = (apiKey: string) =>
  RELAYS.some((relay) => relay.key === apiKey);

/**
 * 供应商地址是 AgentRouter / AnyRouter 官网时，可以不填 Key，改用授权中心里的账号：
 * 转发时换成当前账号绑定的 Key，额度不足自动切到下一个账号。
 */
export function RelayAccountBinding({
  apiKey,
  baseUrl,
  available,
  onApiKeyChange,
}: {
  apiKey: string;
  baseUrl: string;
  /** 只有经 CC Switch 转发的供应商才能用占位值 */
  available: boolean;
  onApiKeyChange: (key: string) => void;
}) {
  const bound = RELAYS.find((relay) => relay.key === apiKey);
  const relay =
    bound ??
    (available
      ? RELAYS.find((relay) => relay.site.test(baseUrl.trim()))
      : undefined);
  if (!relay) return null;
  return (
    <div className="space-y-1 text-body">
      <label className="flex items-center gap-2">
        <input
          type="checkbox"
          checked={!!bound}
          onChange={(event) =>
            onApiKeyChange(event.target.checked ? relay.key : "")
          }
        />
        按账号余额自动切换 {relay.label} 账号
      </label>
      {bound && (
        <p className="text-caption text-fg-2">
          可在「授权中心 → {relay.label}」添加账号、绑定 Key。绑定在 CC Switch
          聚合或路由转发时生效。
        </p>
      )}
    </div>
  );
}
