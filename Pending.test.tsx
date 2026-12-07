// A pending approval is exclusive: another message cannot start while it is
// waiting, and the approval must not be replaced.
import { beforeEach, expect, open, test } from "nsh/test";
import { Local } from "noop-core";
import { resetLocal } from "./test-isolation";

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

test("a second message is rejected while an approval is pending", async () => {
  const app = await open("./App.tsx", {
    network: {
      "POST https://mock.local/v1/chat/completions": {
        body: {
          choices: [{
            message: {
              role: "assistant",
              content: '```tool\n{"tool":"run_shell","args":{"command":"echo pending"}}\n```',
            },
          }],
        },
      },
    },
  });
  const initial = JSON.parse(await Local.request("/state", "{}"));
  await configure(app, `${initial.dataDir}/workspace`);

  await app.press("id:nav-chat");
  await app.type("id:composer", "run it");
  await app.press("id:send");
  await app.waitFor("id:pending-approval");
  const waiting = JSON.parse(await Local.request("/state", "{}"));
  expect(waiting.tasks.length).toBe(1);
  expect(waiting.pending).not.toBeNull();

  // The send control is disabled in the UI; the core guard below is the
  // second line of defence.
  await app.type("id:composer", "second message");
  await expect(app.press("id:send")).rejects.toMatchObject({ code: "ERR_NSH_TEST_DISABLED" });

  let rejected = "";
  try {
    await Local.request("/message", JSON.stringify({ text: "second message" }));
  } catch (e) {
    rejected = String(e);
  }
  expect(rejected).toContain("waiting for approval");

  const after = JSON.parse(await Local.request("/state", "{}"));
  expect(after.tasks.length).toBe(1);
  expect(after.messages.filter((message: { role: string }) => message.role === "user").length).toBe(1);
  expect(after.pending.id).toBe(waiting.pending.id);
  expect(app.requests().length).toBe(1);
});
