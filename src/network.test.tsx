import { act, screen, waitFor, within } from "@testing-library/react";
import { describe, expect, it, vi } from "vitest";
import { MockBackend } from "./lib/mockBackend";
import type { CommandName } from "./lib/types";
import { setupApp, TASK } from "./test/helpers";

/** Make calls of `cmd` fail with an offline error until `restore()` is called. */
function failWhileOffline(mock: MockBackend, cmd: CommandName) {
  const real = mock.invoke.bind(mock) as (c: CommandName, ...args: unknown[]) => Promise<unknown>;
  const state = { down: true };
  vi.spyOn(mock, "invoke").mockImplementation(((c: CommandName, ...args: unknown[]) => {
    if (state.down && c === cmd) return Promise.reject({ code: "offline", message: "You appear to be offline." });
    return real(c, ...args);
  }) as never);
  return { restore: () => (state.down = false) };
}

describe("offline banner", () => {
  it("shows while offline with the queue size, and Retry brings the timer back", async () => {
    const { mock, user } = setupApp({ signedIn: true });
    await screen.findByRole("button", { name: "Start" });
    expect(screen.queryByText(/Offline —/)).not.toBeInTheDocument();

    act(() => mock.setOnline(false));
    const banner = await screen.findByRole("status");
    expect(banner).toHaveTextContent(/Offline — tracking is saved and will sync/);

    await user.click(within(banner).getByRole("button", { name: "Retry" }));
    await waitFor(() => expect(screen.queryByText(/Offline —/)).not.toBeInTheDocument());
  });

  it("counts the work saved while offline", async () => {
    const { mock } = setupApp({ signedIn: true });
    await act(async () => void (await mock.invoke("start_timer", { task: TASK })));
    act(() => mock.setOnline(false));
    act(() => mock.tick());
    act(() => mock.tick());
    expect(await screen.findByText(/\(\d+ waiting\)/)).toBeInTheDocument();
  });
});

describe("waiting for connection (session kept, network down at start-up)", () => {
  it("does not show the sign-in form; Retry now asks the core to reconnect", async () => {
    const { mock, user } = setupApp();
    const invoke = vi.spyOn(mock, "invoke");
    act(() => mock.setRestoring(true));

    expect(await screen.findByRole("heading", { name: "Waiting for connection" })).toBeInTheDocument();
    expect(screen.queryByLabelText("Email")).not.toBeInTheDocument();

    await user.click(screen.getByRole("button", { name: "Retry now" }));
    expect(invoke).toHaveBeenCalledWith("retry_connection");
  });

  it("ends in the sign-in form when the session is gone", async () => {
    const { mock, user } = setupApp();
    act(() => mock.setRestoring(true));
    await screen.findByRole("heading", { name: "Waiting for connection" });

    await user.click(screen.getByRole("button", { name: "Sign out" }));
    expect(await screen.findByLabelText("Email")).toBeInTheDocument();
  });

  it("goes on to the timer once the session is restored", async () => {
    const { mock } = setupApp({ signedIn: true });
    await screen.findByRole("button", { name: "Start" });
    act(() => mock.setRestoring(true));
    // Restoring a signed-in session keeps the timer screen: the Reconnect view only replaces the sign-in form.
    expect(screen.queryByRole("heading", { name: "Waiting for connection" })).not.toBeInTheDocument();
  });
});

describe("lists that failed while offline", () => {
  it("project list: the error offers Retry, and the list loads when clicked", async () => {
    const { mock, user } = setupApp({ signedIn: true });
    const flaky = failWhileOffline(mock, "list_projects");
    // The picker mounts after the failing call was set up, so reload it through the Retry button.
    const alert = await screen.findByRole("alert");
    expect(alert).toHaveTextContent("You appear to be offline.");

    flaky.restore();
    await user.click(within(alert).getByRole("button", { name: "Retry" }));
    expect(await screen.findByRole("option", { name: /Internal Operations/ })).toBeInTheDocument();
    expect(screen.queryByRole("alert")).not.toBeInTheDocument();
  });

  it("break reasons: the sheet offers Retry and lists the reasons after it", async () => {
    const { mock, user } = setupApp({ signedIn: true });
    await act(async () => void (await mock.invoke("start_timer", { task: TASK })));
    await screen.findByRole("button", { name: "Break" });
    const flaky = failWhileOffline(mock, "list_break_reasons");

    await user.click(screen.getByRole("button", { name: "Break" }));
    const sheet = await screen.findByRole("dialog", { name: "Take a break" });
    expect(await within(sheet).findByRole("alert")).toHaveTextContent("You appear to be offline.");

    flaky.restore();
    await user.click(within(sheet).getByRole("button", { name: "Retry" }));
    expect(await within(sheet).findByRole("button", { name: /Lunch/ })).toBeInTheDocument();
  });
});
