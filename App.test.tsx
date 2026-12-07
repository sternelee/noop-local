// The app's store is local: this test opens the real UI, writes a message through
// the Rust core and reads it back. Run it with an isolated data directory:
//   bash test.sh
import { expect, open, test } from "nsh/test";
import { beforeEach } from "nsh/test";
import { resetLocal } from "./test-isolation";

beforeEach(async () => {
  await resetLocal();
});

test("stores a message locally and shows it", async () => {
  const app = await open("./App.tsx");
  await app.waitFor("id:nav-chat");
  expect(app.texts()).toContain("Noop");

  await app.type("id:composer", "hello local");
  await app.press("id:send");
  await app.waitUntil(() => app.texts().includes("hello local"));

  expect(app.texts()).toContain("hello local");
  expect(app.texts().some((text) => text.includes("已保存在本地") || text.includes("Saved locally"))).toBe(true);

  await app.press("id:nav-settings");
  await app.waitFor("id:save");
  expect(app.texts()).toContain("设置");

  // The same store answers after a restart: this is a local app, not a session.
  await app.reopen();
  await app.waitFor("id:nav-chat");
  await app.press("id:nav-chat");
  await app.waitUntil(() => app.texts().includes("hello local"));
  expect(app.texts()).toContain("hello local");
});
