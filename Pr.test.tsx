import { beforeEach, expect, open, test } from "nsh/test";
import { Local } from "noop-core";
import { resetLocal } from "./test-isolation";
beforeEach(async () => { await resetLocal(); });

test("the inbox lists PRs, a taken-over PR is watched, and stopping removes it", async () => {
  const app = await open("./App.tsx");
  await app.press("id:nav-prs");
  await app.waitFor("id:pr-item-42");
  expect(app.texts()).toContain("acme/app#42");
  expect(app.texts()).toContain("Fix the login test");

  // The filter narrows the list at once.
  await app.type("id:pr-filter", "nomatch-xyz");
  await app.waitUntil(() => !app.shows("id:pr-item-42"));
  expect(app.texts()).toContain("没有匹配的 PR");
  await app.clear("id:pr-filter");
  await app.waitUntil(() => app.shows("id:pr-item-42"));
  // The title and the repo#number chip open the PR in the browser.
  await app.press("id:pr-title-42");
  expect(app.openedUrls()).toContain("https://github.com/acme/app/pull/42");
  await app.press("id:pr-ref-42");
  expect(app.openedUrls().filter((url) => url === "https://github.com/acme/app/pull/42").length).toBe(2);

  // Picking an agent repaints the chip at once, without a page switch.
  const styleOf = (selector: string) => JSON.stringify(app.viewStyle(selector));
  const localBefore = styleOf("id:pr-agent-42-local");
  const codexBefore = styleOf("id:pr-agent-42-codex");
  await app.press("id:pr-agent-42-local");
  await app.waitUntil(() => styleOf("id:pr-agent-42-local") !== localBefore);
  expect(styleOf("id:pr-agent-42-codex")).toBe(codexBefore);

  await app.press("id:pr-watch-42");
  await app.waitFor("id:pr-watched-42");
  expect(app.texts()).toContain("当前 Provider");
  // The watched row links to the same PR.
  await app.press("id:pr-watched-title-42");
  expect(app.openedUrls().filter((url) => url === "https://github.com/acme/app/pull/42").length).toBe(3);
  let state = JSON.parse(await Local.request("/state", "{}"));
  expect(state.prs.length).toBe(1);
  expect(state.prs[0].agent).toBe("");

  await app.press("id:pr-poll");
  await app.waitUntil(() => {
    const raw = app.texts().join(" ");
    return raw.includes("立即检查已接管") || raw.includes("Check watched now");
  });
  state = JSON.parse(await Local.request("/state", "{}"));
  expect(state.tasks.length).toBe(1);
  expect(state.tasks[0].pr).toBe("https://github.com/acme/app/pull/42");
  expect(state.tasks[0].title).toContain("PR #42");

  await app.press("id:pr-stop-42");
  await app.waitUntil(() => !app.shows("id:pr-watched-42"));
  state = JSON.parse(await Local.request("/state", "{}"));
  expect(state.prs.length).toBe(0);
});
