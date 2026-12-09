// The ticket inbox through the real UI, with the headless runner answering the
// YouTrack request: no token and no network are used outside the stub.
import { beforeEach, expect, open, test } from "nsh/test";
import { Local } from "noop-core";
import { resetLocal } from "./test-isolation";

beforeEach(async () => { await resetLocal(); });

test("the inbox lists tickets and taking one over starts a task for the picked agent", async () => {
  const app = await open("./App.tsx", {
    network: {
      // The inbox request carries a query string, so the route ends in a
      // wildcard to match it whole.
      "GET https://mock.local/api/issues?*": {
        body: [
          {
            idReadable: "WATI-123",
            summary: "Fix the login page",
            updated: 1767323045000, // the real API sends epoch milliseconds
            project: { shortName: "WATI" },
            customFields: [{ name: "State", value: { name: "1. Open" } }],
          },
          {
            idReadable: "WATI-124",
            summary: "Older ticket",
            updated: 1764547200000,
            project: { shortName: "WATI" },
            customFields: [{ name: "State", value: { name: "2.2 Code Review" } }],
          },
        ],
      },
    },
  });

  await app.press("id:nav-settings");
  await app.waitFor("id:setting-youtrack-url");
  for (const [id, value] of [
    ["setting-locale", "en"],
    ["setting-youtrack-url", "https://mock.local"],
    ["setting-youtrack-token", "test-token"],
  ]) {
    await app.clear(`id:${id}`);
    await app.type(`id:${id}`, value);
  }
  await app.press("id:save");
  await app.waitUntil(() => app.texts().includes("Settings and memory saved"));

  await app.press("id:nav-tickets");
  await app.waitFor("id:ticket-item-WATI-123");
  expect(app.texts()).toContain("WATI-123");
  expect(app.texts()).toContain("Fix the login page");
  expect(app.texts()).toContain("1. Open");
  expect(app.texts()).toContain("WATI");
  expect(app.texts()).toContain("2026-01-02 03:04");

  // The filter narrows the list at once; the empty section says so.
  await app.type("id:ticket-filter", "Older");
  await app.waitUntil(() => app.shows("id:ticket-item-WATI-124") && !app.shows("id:ticket-item-WATI-123"));
  expect(app.texts()).toContain("No tickets match the filter.");
  await app.clear("id:ticket-filter");
  await app.waitUntil(() => app.shows("id:ticket-item-WATI-123"));
  // The title opens the ticket in the browser.
  await app.press("id:ticket-title-WATI-123");
  expect(app.openedUrls()).toContain("https://mock.local/issue/WATI-123");

  // Picking an agent repaints the chip at once, without a page switch.
  const styleOf = (selector: string) => JSON.stringify(app.viewStyle(selector));
  const localBefore = styleOf("id:ticket-agent-WATI-123-local");
  await app.press("id:ticket-agent-WATI-123-local");
  await app.waitUntil(() => styleOf("id:ticket-agent-WATI-123-local") !== localBefore);
  expect(styleOf("id:ticket-agent-WATI-124-local")).toBe(localBefore);

  await app.press("id:ticket-take-WATI-123");
  await app.waitUntil(() => app.shows("id:composer"));

  const state = JSON.parse(await Local.request("/state", "{}"));
  expect(state.tasks.length).toBe(1);
  expect(state.tasks[0].title).toContain("WATI-123");
  expect(state.tasks[0].agent).toBe("");
  expect(state.tasks[0].status).toBe("done");
});
