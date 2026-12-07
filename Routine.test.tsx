// M4: routines are saved prompts the owner runs by hand. Running one sends it
// as a normal message, so it creates a task and goes through the same agent.
import { beforeEach, expect, open, test } from "nsh/test";
import { Local } from "noop-core";
import { resetLocal } from "./test-isolation";

beforeEach(async () => {
  await resetLocal();
});

test("a routine is saved, run as a message, kept across reopen and deleted", async () => {
  const app = await open("./App.tsx", {
    network: {
      "POST https://mock.local/v1/chat/completions": {
        body: { choices: [{ message: { role: "assistant", content: "routine done" } }] },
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

  await app.press("id:nav-routines");
  await app.type("id:routine-name", "Daily");
  await app.type("id:routine-prompt", "Summarize my day.");
  await app.press("id:save-routine");
  await app.waitUntil(() => app.texts().includes("Routine saved"));
  await app.waitFor("id:routine-R-0001");

  await app.press("id:run-R-0001");
  await app.waitUntil(() => app.texts().includes("routine done"));
  expect(app.texts()).toContain("Summarize my day.");

  const state = JSON.parse(await Local.request("/state", "{}"));
  expect(state.tasks.at(-1).title).toBe("Summarize my day.");
  expect(state.routines[0].name).toBe("Daily");

  await app.reopen();
  await app.press("id:nav-routines");
  await app.waitFor("id:routine-R-0001");
  await app.press("id:delete-R-0001");
  await app.waitUntil(() => !app.shows("id:routine-R-0001"));
  const after = JSON.parse(await Local.request("/state", "{}"));
  expect(after.routines.length).toBe(0);
});
