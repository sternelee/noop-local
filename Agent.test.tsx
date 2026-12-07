// M3: the model asks for a tool, the core runs it (or waits for approval),
// and the task list records the run. The network is the headless runner's stub.
import { expect, open, test } from "nsh/test";
import { beforeEach } from "nsh/test";
import { resetLocal } from "./test-isolation";
import { Local } from "noop-core";

beforeEach(async () => {
  await resetLocal();
});

async function configure(app: Awaited<ReturnType<typeof open>>, workspace: string) {
  await app.press("id:nav-settings");
  await app.waitFor("id:setting-provider");
  for (const [id, value] of [
    ["setting-locale", "en"],
    ["setting-provider", "openai"],
    ["setting-model", "mock-model"],
    ["setting-api-base", "https://mock.local"],
    ["setting-api-key", "test-key"],
    ["setting-workspace", workspace],
  ]) {
    await app.clear(`id:${id}`);
    await app.type(`id:${id}`, value);
  }
  await app.press("id:save");
  await app.waitUntil(() => app.texts().includes("Settings and memory saved"));
}

test("a read-only tool runs at once and the task is recorded", async () => {
  let turn = 0;
  const app = await open("./App.tsx", {
    network: {
      "POST https://mock.local/v1/chat/completions": () => {
        turn += 1;
        return {
          body: {
            choices: [{
              message: {
                role: "assistant",
                content: turn === 1
                  ? '```tool\n{"tool":"list_files","args":{"path":"."}}\n```'
                  : "All done from the tool.",
              },
            }],
          },
        };
      },
    },
  });
  const state = JSON.parse(await Local.request("/state", "{}"));
  await configure(app, `${state.dataDir}/workspace`);

  await app.press("id:nav-chat");
  await app.type("id:composer", "what is here?");
  await app.press("id:send");
  await app.waitUntil(() => app.texts().includes("All done from the tool."));

  expect(app.texts().some((text) => text.includes("list_files"))).toBe(true);
  await app.press("id:nav-tasks");
  await app.waitFor("id:task-T-0001");
  expect(app.texts()).toContain("Done");
  expect(app.texts()).toContain("what is here?");
});

test("a shell command waits for approval and a denial reaches the model", async () => {
  let turn = 0;
  const app = await open("./App.tsx", {
    network: {
      "POST https://mock.local/v1/chat/completions": () => {
        turn += 1;
        return {
          body: {
            choices: [{
              message: {
                role: "assistant",
                content: turn === 1
                  ? '```tool\n{"tool":"run_shell","args":{"command":"echo should-not-run"}}\n```'
                  : "Understood, I will not run it.",
              },
            }],
          },
        };
      },
    },
  });
  const state = JSON.parse(await Local.request("/state", "{}"));
  await configure(app, `${state.dataDir}/workspace`);

  await app.press("id:nav-chat");
  await app.type("id:composer", "run the command");
  await app.press("id:send");
  await app.waitFor("id:pending-approval");
  expect(app.texts().some((text) => text.includes("run_shell"))).toBe(true);
  expect(app.texts().some((text) => text.includes("echo should-not-run"))).toBe(true);

  await app.press("id:pending-deny");
  await app.waitUntil(() => app.texts().includes("Understood, I will not run it."));
  expect(app.texts().some((text) => text.includes("denied"))).toBe(true);
  expect(app.shows("id:pending-approval")).toBe(false);
});


test("a write approval shows its content and runs after approval", async () => {
  let turn = 0;
  const app = await open("./App.tsx", {
    network: {
      "POST https://mock.local/v1/chat/completions": () => {
        turn += 1;
        return {
          body: {
            choices: [{
              message: {
                role: "assistant",
                content: turn === 1
                  ? '```tool\n{"tool":"write_file","args":{"path":"note.txt","content":"approval-ok"}}\n```'
                  : turn === 2
                    ? '```tool\n{"tool":"read_file","args":{"path":"note.txt"}}\n```'
                    : "Read it back.",
              },
            }],
          },
        };
      },
    },
  });
  const state = JSON.parse(await Local.request("/state", "{}"));
  await configure(app, `${state.dataDir}/workspace`);

  await app.press("id:nav-chat");
  await app.type("id:composer", "write a note");
  await app.press("id:send");
  await app.waitFor("id:pending-approval");
  await app.waitFor("id:pending-content");
  expect(app.texts()).toContain("approval-ok");
  expect(app.texts().some((text) => text.includes("write_file") && text.includes("note.txt"))).toBe(true);

  await app.press("id:pending-approve");
  await app.waitUntil(() => app.texts().includes("Read it back."));
  expect(app.texts().some((text) => text.includes("read_file") && text.includes("approval-ok"))).toBe(true);

  const after = JSON.parse(await Local.request("/state", "{}"));
  expect(after.tasks[0].status).toBe("done");
});
