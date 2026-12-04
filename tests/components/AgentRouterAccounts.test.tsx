import {
  act,
  fireEvent,
  render,
  screen,
  waitFor,
} from "@testing-library/react";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import {
  RelayAccounts,
  type RelaySite,
} from "@/components/settings/auth/AgentRouterAccounts";

const invokeMock = vi.hoisted(() => vi.fn());
vi.mock("@tauri-apps/api/core", () => ({
  invoke: invokeMock,
  isTauri: () => false,
}));
vi.mock("@/lib/api", () => ({ settingsApi: { openExternal: vi.fn() } }));

let client: QueryClient;
let getToken: () => Promise<number>;
let pendingChrome: string | undefined;

const calls = (command: string) =>
  invokeMock.mock.calls.filter(([name]) => name === command);

function renderAccounts(site: RelaySite) {
  client = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  render(
    <QueryClientProvider client={client}>
      <RelayAccounts site={site} />
    </QueryClientProvider>,
  );
}

/** 展开账号的「管理」，返回里面的「获取 token」按钮 */
async function openTokenRecovery() {
  renderAccounts("agentrouter");
  fireEvent.click((await screen.findAllByRole("button", { name: "管理" }))[0]);
  return screen.findByRole("button", { name: "获取 token" });
}

beforeEach(() => {
  getToken = () => Promise.resolve(778172);
  pendingChrome = undefined;
  invokeMock.mockReset();
  invokeMock.mockImplementation(
    (command: string, args?: { action?: { type: string } }) => {
      if (command === "agentrouter_accounts") {
        return Promise.resolve({
          accounts: {
            778172: {
              id: 778172,
              name: "linuxdo_778172",
              balance: 815,
              updated: 1,
              key_id: 12,
            },
            778173: {
              id: 778173,
              name: "github_778173",
              balance: 5.5,
              updated: 1,
              key_id: null,
            },
          },
          named_logins: { 778172: "linuxdo", 778173: "github" },
          active: 778172,
          pending_chrome: pendingChrome,
        });
      }
      if (command === "agentrouter_get_token") return getToken();
      if (command === "agentrouter_login") return Promise.resolve(null);
      if (command === "agentrouter_finish_login") return Promise.resolve(9001);
      if (command === "agentrouter_manage" && args?.action?.type === "keys")
        return Promise.resolve([]);
      return Promise.reject(Error("Expired system token"));
    },
  );
});

afterEach(() => client?.clear());

describe("AgentRouter accounts", () => {
  it("summarises the accounts and marks the active, candidate and unbound ones", async () => {
    renderAccounts("agentrouter");
    expect(await screen.findByText("当前")).toBeInTheDocument();
    expect(screen.getByText("未绑定 Key")).toBeInTheDocument();
    expect(screen.getByText(/2 个账号 · 合计 \$ 820\.50/)).toBeInTheDocument();
    expect(screen.getAllByRole("button", { name: "领取" })).toHaveLength(2);
    expect(invokeMock).toHaveBeenCalledWith("agentrouter_accounts", {
      site: "agentrouter",
    });
  });

  it("recovers the token from the account's management panel", async () => {
    const button = await openTokenRecovery();
    fireEvent.click(button);
    await waitFor(() =>
      expect(invokeMock).toHaveBeenCalledWith("agentrouter_get_token", {
        id: 778172,
        login: null,
      }),
    );
    await waitFor(() =>
      expect(screen.getByRole("status")).toHaveTextContent(
        "已获取并保存新系统访问令牌",
      ),
    );
  });

  it("prevents duplicate clicks while browser generation is pending", async () => {
    let complete!: (id: number) => void;
    getToken = () =>
      new Promise((resolve) => {
        complete = resolve;
      });
    const button = await openTokenRecovery();
    fireEvent.click(button);
    expect(screen.getByRole("button", { name: "正在获取…" })).toBeDisabled();
    fireEvent.click(button);
    expect(calls("agentrouter_get_token")).toHaveLength(1);
    await act(async () => complete(778172));
    await waitFor(() =>
      expect(screen.getByRole("button", { name: "获取 token" })).toBeEnabled(),
    );
  });

  it("shows recovery errors and allows the user to retry", async () => {
    getToken = () => Promise.reject(Error("Chrome 登录的账号与所选账号不匹配"));
    fireEvent.click(await openTokenRecovery());
    await waitFor(() =>
      expect(screen.getByRole("status")).toHaveTextContent("账号不匹配"),
    );
    expect(screen.getByRole("button", { name: "获取 token" })).toBeEnabled();
    getToken = () => Promise.resolve(778172);
    fireEvent.click(screen.getByRole("button", { name: "获取 token" }));
    await waitFor(() =>
      expect(screen.getByRole("status")).toHaveTextContent("自动换签已恢复"),
    );
  });
});

describe("AnyRouter accounts", () => {
  it("manages the same accounts without claiming or token generation", async () => {
    renderAccounts("anyrouter");
    fireEvent.click(
      (await screen.findAllByRole("button", { name: "管理" }))[0],
    );
    expect(
      await screen.findByRole("button", { name: "打开专用 Chrome" }),
    ).toBeInTheDocument();
    expect(screen.queryByRole("button", { name: "领取" })).toBeNull();
    expect(screen.queryByRole("button", { name: "获取 token" })).toBeNull();
    expect(invokeMock).toHaveBeenCalledWith("agentrouter_manage", {
      site: "anyrouter",
      action: { type: "keys", id: 778172 },
    });
  });

  it("associates a Chrome login with the pasted user ID and access token", async () => {
    pendingChrome = "5b0c1f0e-7d0b-4a53-9b2e-0d6f7f6f0a11";
    renderAccounts("anyrouter");
    const id = await screen.findByLabelText("个人设置页的用户 ID");
    const submit = screen.getByRole("button", { name: "核对并关联" });
    fireEvent.change(screen.getByLabelText("访问令牌"), {
      target: { value: " token-value " },
    });
    expect(submit).toBeDisabled();
    fireEvent.change(id, { target: { value: "9001" } });
    fireEvent.click(submit);
    await waitFor(() =>
      expect(invokeMock).toHaveBeenCalledWith("agentrouter_finish_login", {
        site: "anyrouter",
        ticket: pendingChrome,
        token: "token-value",
        id: 9001,
      }),
    );
    await waitFor(() =>
      expect(screen.getByRole("status")).toHaveTextContent("账号 #9001 已关联"),
    );
  });

  it("imports pasted accounts for the selected site", async () => {
    renderAccounts("anyrouter");
    await screen.findByText("当前");
    fireEvent.click(screen.getByRole("button", { name: "添加账号" }));
    fireEvent.click(screen.getByRole("button", { name: "粘贴令牌" }));
    fireEvent.change(screen.getByLabelText("待导入账号"), {
      target: { value: "9002,token-b" },
    });
    fireEvent.click(screen.getByRole("button", { name: "导入并核对" }));
    await waitFor(() =>
      expect(invokeMock).toHaveBeenCalledWith("agentrouter_manage", {
        site: "anyrouter",
        action: { type: "import", id: 9002, token: "token-b" },
      }),
    );
    // 导入失败的行留在输入框里，方便改完重试
    await waitFor(() =>
      expect(screen.getByRole("status")).toHaveTextContent("已导入 0 个账号"),
    );
    expect(screen.getByLabelText("待导入账号")).toHaveValue("9002,token-b");
  });
});
