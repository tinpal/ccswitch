import {
  act,
  fireEvent,
  render,
  screen,
  waitFor,
} from "@testing-library/react";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { AgentRouterAccounts } from "@/components/settings/auth/AgentRouterAccounts";

const invokeMock = vi.hoisted(() => vi.fn());
vi.mock("@tauri-apps/api/core", () => ({
  invoke: invokeMock,
  isTauri: () => false,
}));
vi.mock("@/lib/api", () => ({ settingsApi: { openExternal: vi.fn() } }));

let client: QueryClient;
let getToken: () => Promise<number>;

async function renderAccounts() {
  client = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  render(
    <QueryClientProvider client={client}>
      <AgentRouterAccounts />
    </QueryClientProvider>,
  );
  return screen.findByRole("button", { name: "获取 token" });
}

describe("AgentRouter browser token recovery", () => {
  beforeEach(() => {
    getToken = () => Promise.resolve(778172);
    invokeMock.mockReset();
    invokeMock.mockImplementation((command: string) => {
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
          },
          named_logins: { 778172: "linuxdo" },
          active: 778172,
        });
      }
      if (command === "agentrouter_get_token") return getToken();
      return Promise.reject(Error("Expired system token"));
    });
  });

  afterEach(() => client?.clear());

  it("places token recovery after claim and uses the browser command for the selected account", async () => {
    const button = await renderAccounts();
    expect(button.previousElementSibling).toBe(
      screen.getByRole("button", { name: "领取" }),
    );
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
    expect(
      invokeMock.mock.calls.some(
        ([command]) => command === "agentrouter_manage",
      ),
    ).toBe(false);
  });

  it("prevents duplicate clicks while browser generation is pending", async () => {
    let complete!: (id: number) => void;
    getToken = () =>
      new Promise((resolve) => {
        complete = resolve;
      });
    const button = await renderAccounts();
    fireEvent.click(button);
    expect(screen.getByRole("button", { name: "正在获取…" })).toBeDisabled();
    fireEvent.click(button);
    expect(
      invokeMock.mock.calls.filter(
        ([command]) => command === "agentrouter_get_token",
      ),
    ).toHaveLength(1);
    await act(async () => complete(778172));
    await waitFor(() =>
      expect(screen.getByRole("button", { name: "获取 token" })).toBeEnabled(),
    );
  });

  it("shows recovery errors and allows the user to retry", async () => {
    getToken = () => Promise.reject(Error("Chrome 登录的账号与所选账号不匹配"));
    fireEvent.click(await renderAccounts());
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
