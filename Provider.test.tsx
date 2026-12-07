// The provider path through the real UI, with the headless runner answering the
// request: no real API key and no network are used.
import { expect, open, test } from "nsh/test";
import { beforeEach } from "nsh/test";
import { resetLocal } from "./test-isolation";

beforeEach(async () => {
  await resetLocal();
});

test("a message reaches the configured provider and is stored", async () => {
  const app = await open("./App.tsx", {
    network: {
      "POST https://mock.local/v1/chat/completions": {
        body: { choices: [{ message: { role: "assistant", content: "mock reply from provider" } }] },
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
  await app.type("id:composer", "ping");
  await app.press("id:send");
  await app.waitUntil(() => app.texts().includes("mock reply from provider"));

  expect(app.texts()).toContain("mock reply from provider");
  const request = app.requests().find((r) => r.url === "https://mock.local/v1/chat/completions");
  expect(request?.method).toBe("POST");
  expect(request?.headers["authorization"]).toBe("Bearer test-key");
  expect(request?.body).toContain('"model":"mock-model"');
});

test("the Anthropic path sends its key header and reads text blocks", async () => {
  const app = await open("./App.tsx", {
    network: {
      "POST https://mock.local/v1/messages": {
        body: { content: [{ type: "text", text: "anthropic reply" }] },
      },
    },
  });

  await app.press("id:nav-settings");
  await app.waitFor("id:setting-provider");
  for (const [id, value] of [
    ["setting-locale", "en"],
    ["setting-provider", "anthropic"],
    ["setting-model", "mock-claude"],
    ["setting-api-base", "https://mock.local"],
    ["setting-api-key", "anthropic-key"],
  ]) {
    await app.clear(`id:${id}`);
    await app.type(`id:${id}`, value);
  }
  await app.press("id:save");
  await app.waitUntil(() => app.texts().includes("Settings and memory saved"));

  await app.press("id:nav-chat");
  await app.type("id:composer", "ping");
  await app.press("id:send");
  await app.waitUntil(() => app.texts().includes("anthropic reply"));

  const request = app.requests().find((r) => r.url === "https://mock.local/v1/messages");
  expect(request?.headers["x-api-key"]).toBe("anthropic-key");
  expect(request?.headers["anthropic-version"]).toBe("2023-06-01");
  expect(request?.body).toContain('"system"');
});

test("provider choices expose Claude Code and Codex and hide API keys for CLIs", async () => {
  const app = await open("./App.tsx");
  await app.press("id:nav-settings");
  await app.waitFor("id:setting-provider");

  for (const id of ["provider-anthropic", "provider-openai", "provider-ollama", "provider-claude-code", "provider-codex"]) {
    expect(app.shows(`id:${id}`)).toBe(true);
  }

  await app.press("id:provider-claude-code");
  await app.waitUntil(() => !app.shows("id:setting-api-key"));
  expect(app.texts()).toContain("Claude Code");
  expect(app.texts().some((text) => text.includes("CLI"))).toBe(true);

  await app.press("id:provider-codex");
  await app.waitFor("id:provider-codex");

  await app.press("id:provider-anthropic");
  await app.waitFor("id:setting-api-key");
});
