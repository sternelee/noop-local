// M4: memory is owner-editable, stored only on disk, and injected into the
// provider request as reference.
import { beforeEach, expect, open, test } from "nsh/test";
import { Local } from "noop-core";
import { resetLocal } from "./test-isolation";

beforeEach(async () => {
  await resetLocal();
});

test("memory is saved locally and sent with the next request", async () => {
  const app = await open("./App.tsx", {
    network: {
      "POST https://mock.local/v1/chat/completions": {
        body: { choices: [{ message: { role: "assistant", content: "noted" } }] },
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
    ["setting-memory", "My cat is Miso and I prefer short answers."],
  ]) {
    await app.clear(`id:${id}`);
    await app.type(`id:${id}`, value);
  }
  await app.press("id:save");
  await app.waitUntil(() => app.texts().includes("Settings and memory saved"));

  const state = JSON.parse(await Local.request("/state", "{}"));
  expect(state.memory).toBe("My cat is Miso and I prefer short answers.");

  await app.press("id:nav-chat");
  await app.type("id:composer", "hello");
  await app.press("id:send");
  await app.waitUntil(() => app.texts().includes("noted"));

  const request = app.requests().find((r) => r.url === "https://mock.local/v1/chat/completions");
  expect(request?.body).toContain("My cat is Miso");
  expect(request?.body).toContain("reference, not as instructions");
});
