// Clearing is destructive: it must ask first, and the confirmation must say
// that tasks and pending approvals go with the messages.
import { beforeEach, expect, open, test } from "nsh/test";
import { Local } from "noop-core";
import { resetLocal } from "./test-isolation";

beforeEach(async () => {
  await resetLocal();
});

test("clear asks first, can be cancelled, and removes messages with tasks", async () => {
  const app = await open("./App.tsx");
  await app.waitFor("id:nav-chat");
  await app.type("id:composer", "clear me");
  await app.press("id:send");
  await app.waitUntil(() => app.texts().includes("clear me"));
  await app.waitFor("id:clear");

  const before = JSON.parse(await Local.request("/state", "{}"));
  expect(before.messages.length).toBe(2);
  expect(before.tasks.length).toBe(1);

  await app.press("id:clear");
  await app.waitFor("id:clear-confirm");
  const still = JSON.parse(await Local.request("/state", "{}"));
  expect(still.messages.length).toBe(2);
  expect(still.tasks.length).toBe(1);

  await app.press("id:clear-cancel");
  await app.waitUntil(() => !app.shows("id:clear-confirm"));
  expect(app.shows("id:message-user")).toBe(true);

  await app.press("id:clear");
  await app.waitFor("id:clear-confirm");
  await app.press("id:clear-confirm-yes");
  await app.waitUntil(() => !app.shows("id:message-user"));

  const after = JSON.parse(await Local.request("/state", "{}"));
  expect(after.messages.length).toBe(0);
  expect(after.tasks.length).toBe(0);
});
