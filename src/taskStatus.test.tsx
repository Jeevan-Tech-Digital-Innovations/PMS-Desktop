import { act, screen, waitFor } from "@testing-library/react";
import { describe, expect, it } from "vitest";
import { setupApp, TASK } from "./test/helpers";

type App = ReturnType<typeof setupApp>;

const start = (mock: App["mock"]) => act(async () => void (await mock.invoke("start_timer", { task: TASK })));
const openMenu = async (user: App["user"], label: RegExp) => user.click(await screen.findByRole("button", { name: label }));

describe("task status", () => {
  it("member: submits the running task for review; the timer keeps running", async () => {
    const { mock, user } = setupApp({ signedIn: true });
    await start(mock);
    await openMenu(user, /Task status: In Progress/);
    expect(screen.getAllByRole("menuitem").map((i) => i.textContent)).toEqual(["Review"]);

    await user.click(screen.getByRole("menuitem", { name: "Review" }));
    expect(await screen.findByText("Submitted for review. Your timer is still running.")).toBeInTheDocument();
    expect(screen.getByTitle("Waiting for your manager's review")).toHaveTextContent("Review");
    expect(screen.queryByRole("button", { name: /Task status/ })).not.toBeInTheDocument();
    expect(screen.getByText("Working")).toBeInTheDocument();
  });

  it("admin: completing the running task stops the timer", async () => {
    const { mock, user } = setupApp({ signedIn: true, admin: true });
    await start(mock);
    await openMenu(user, /Task status: In Progress/);
    await user.click(screen.getByRole("menuitem", { name: "Completed (stops timer)" }));
    expect(await screen.findByRole("button", { name: "Start" })).toBeInTheDocument();
    expect((await mock.invoke("get_task_status", { taskId: TASK.taskId })).status).toBe("completed");
  });

  it("admin: another task can't be completed while the timer runs, and the timer survives", async () => {
    const { mock, user, store } = setupApp({ signedIn: true, admin: true });
    await start(mock);
    act(() => store.openPicker());
    await user.type(await screen.findByRole("searchbox", { name: "Find a task" }), "team meeting");
    await user.click(await screen.findByRole("button", { name: /^Team meeting/ }));
    await openMenu(user, /Task status: Open Task/);
    await user.click(screen.getByRole("menuitem", { name: "Completed" }));
    expect(await screen.findByText(/Your timer is running on another task/)).toBeInTheDocument();
    expect((await mock.invoke("get_timer")).task?.taskId).toBe(TASK.taskId);
  });

  it("picker: In Progress starts the timer on the chosen task", async () => {
    const { user } = setupApp({ signedIn: true });
    await user.type(await screen.findByRole("searchbox", { name: "Find a task" }), "team meeting");
    await user.click(await screen.findByRole("button", { name: /^Team meeting/ }));
    await openMenu(user, /Task status: Open Task/);
    await user.click(screen.getByRole("menuitem", { name: "In Progress (starts timer)" }));
    expect(await screen.findByRole("heading", { name: "Team meeting" })).toBeInTheDocument();
  });

  it("picks up a change made on the web when the window gets focus", async () => {
    const { mock } = setupApp({ signedIn: true });
    await start(mock);
    await screen.findByRole("button", { name: /Task status: In Progress/ });
    await mock.invoke("set_task_status", { task: TASK, status: "review" });
    act(() => void window.dispatchEvent(new Event("focus")));
    await waitFor(() => expect(screen.getByTitle("Waiting for your manager's review")).toBeInTheDocument());
  });
});
