// M4: a failed task can be retried; the retry is a new task with the same text.
import { beforeEach, expect, open, test } from "nsh/test";
import { Local } from "noop-core";
import { resetLocal } from "./test-isolation";

beforeEach(async () => {
  await resetLocal();
});

test("a failed task is retried as a new task", async () => {
  let turn = 0;
  const app = await open("./App.tsx", {
    network: {
      "POST https://mock.local/v1/chat/completions": () => {
        turn += 1;
        if (turn === 1) {
          return { status: 500, body: { error: { message: "boom" } } };
        }
        return { body: { choices: [{ message: { role: "assistant", content: "recovered" } }] } };
      },
    },
  });

  await app.press("id:nav-settings");
  await app.waitFor("id:setting-provider");
  for (const [id, value] of [
    ["setting-locale", "en"],
    ["setting-provider", "openai"],
    ["setting-model", "mock-model"],
    ["setting-api-base", "https://mock.local"],
    ["setting-api-key", "test-key"],
  ]) {
    await app.clear(`id:${id}`);
    await app.type(`id:${id}`, value);
  }
  await app.press("id:save");
  await app.waitUntil(() => app.texts().includes("Settings and memory saved"));

  await app.press("id:nav-chat");
  await app.type("id:composer", "first try");
  await app.press("id:send");
  await app.waitUntil(() => app.texts().some((line) => line.includes("The agent stopped")));

  const failed = JSON.parse(await Local.request("/state", "{}"));
  expect(failed.tasks[0].status).toBe("failed");

  await app.press("id:nav-tasks");
  await app.waitFor("id:retry-T-0001");
  await app.press("id:retry-T-0001");
  await app.waitUntil(() => app.texts().includes("recovered"));

  const after = JSON.parse(await Local.request("/state", "{}"));
  expect(after.tasks.length).toBe(2);
  expect(after.tasks[0].status).toBe("failed");
  expect(after.tasks[1].id).toBe("T-0002");
  expect(after.tasks[1].status).toBe("done");
});
