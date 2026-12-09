// Layer 4: the merge channel. After its verdict the agent may call
// merge_pull_request. A green, listed PR raises a card the owner decides on,
// and choosing merge runs `gh pr merge` pinned to the reviewed head; a red PR
// raises no card and the refusal reaches the model. The network is the
// headless runner's stub; `gh` is test.sh's fake, which reads its CI from
// <data dir>/gh-fake/checks.json and logs merges to <data dir>/gh-fake.log.
// The runner has no per-test environment, so the tests write and read those
// files through the app's own write_file / read_file tools.
import { beforeEach, expect, open, test } from "nsh/test";
import { Local } from "noop-core";
import { resetLocal } from "./test-isolation";

beforeEach(async () => {
  await resetLocal();
});

const GREEN = JSON.stringify([{ name: "ci", status: "COMPLETED", conclusion: "SUCCESS" }]);
const RED = JSON.stringify([{ name: "ci", status: "COMPLETED", conclusion: "FAILURE" }]);

const toolBlock = (tool: string, args: Record<string, unknown>) =>
  "```tool\n" + JSON.stringify({ tool, args }) + "\n```";
const mergeBlock = () => toolBlock("merge_pull_request", { repo: "acme/app", number: 42, head: "abc123", method: "squash" });

type Message = { role: string; content: string };

/** The stub answers from the last message of the request, not a turn count. */
function replyTo(body: string, checks: string): string {
  const messages = (JSON.parse(body).messages ?? []) as Message[];
  const last = messages[messages.length - 1]?.content ?? "";
  if (last.includes("Review GitHub PR #42")) return mergeBlock();
  if (last.trim() === "prime the fake gh") return toolBlock("write_file", { path: "gh-fake/checks.json", content: checks });
  if (last.includes("gh-fake/checks.json") && last.includes("→ wrote")) return "Fake CI is set.";
  if (last.includes("merged acme/app#42")) return toolBlock("read_file", { path: "gh-fake.log" });
  if (last.includes("read_file · gh-fake.log →")) return "Merged, as the log shows.";
  if (last.includes("cannot merge acme/app#42")) return "Holding: CI is red.";
  return "Nothing to do.";
}

const openWithFakeCi = (checks: string) =>
  open("./App.tsx", {
    // A tall, wide window: the whole card, its buttons and the composer fit
    // on screen without scrolling.
    width: 1280,
    height: 1400,
    network: {
      "POST https://mock.local/v1/chat/completions": (request) => ({
        body: { choices: [{ message: { role: "assistant", content: replyTo(request.body ?? "", checks) } }] },
      }),
    },
  });

const chatBodies = (app: Awaited<ReturnType<typeof open>>) =>
  app.requests().filter((r) => r.url === "https://mock.local/v1/chat/completions").map((r) => r.body ?? "");

async function configure(app: Awaited<ReturnType<typeof open>>, workspace: string) {
  await app.press("id:nav-settings");
  await app.waitFor("id:setting-provider");
  for (const [id, value] of [
    ["setting-locale", "en"],
    ["setting-provider", "openai"],
    ["setting-model", "mock-model"],
    ["setting-api-base", "https://mock.local"],
    ["setting-api-key", "test-key"],
    // The data directory is the workspace, so the agent's file tools reach
    // the fake's config and log beside it.
    ["setting-workspace", workspace],
    ["setting-merge-repos", "acme/app"],
  ]) {
    await app.clear(`id:${id}`);
    await app.type(`id:${id}`, value);
  }
  await app.press("id:save");
  await app.waitUntil(() => app.texts().includes("Settings and memory saved"));
}

/** Hands the fake its CI through a write the owner approves. */
async function primeFake(app: Awaited<ReturnType<typeof open>>) {
  await app.press("id:nav-chat");
  await app.type("id:composer", "prime the fake gh");
  await app.press("id:send");
  await app.press("id:pending-approve");
  await app.waitUntil(() => app.texts().includes("Fake CI is set."));
}

/** Takes the PR over for the local provider, whose poll runs the agent. */
async function watchPr(app: Awaited<ReturnType<typeof open>>) {
  await app.press("id:nav-prs");
  await app.waitFor("id:pr-item-42");
  await app.press("id:pr-agent-42-local");
  await app.press("id:pr-watch-42");
  await app.waitFor("id:pr-watched-42");
  await app.press("id:nav-chat");
}

test("merge: a green listed PR raises a card, and choosing merge runs gh pr merge pinned to the head", async () => {
  const app = await openWithFakeCi(GREEN);
  const initial = JSON.parse(await Local.request("/state", "{}"));
  await configure(app, initial.dataDir);
  await primeFake(app);
  await watchPr(app);
  await app.waitFor("id:pending-option-merge");

  expect(app.texts()).toContain("Merge acme/app#42 now?");
  expect(app.texts().some((text) => text.includes("CI: 1 checks passed"))).toBe(true);
  expect(app.texts().some((text) => text.includes("Merge now (squash)"))).toBe(true);
  const waiting = JSON.parse(await Local.request("/state", "{}"));
  expect(waiting.pending.kind).toBe("question");
  expect(waiting.pending.tool).toBe("merge_pull_request");
  expect(waiting.pending.args.head).toBe("abc123");
  expect(waiting.pending.args.method).toBe("squash");
  expect(waiting.pending.options.map((option: { id: string; run: boolean }) => [option.id, option.run])).toEqual([["merge", true], ["hold", false]]);
  expect(waiting.pending.recommendation).toBe("merge");

  await app.press("id:pending-option-merge");
  await app.waitUntil(() => app.texts().includes("Merged, as the log shows."));

  const afterMerge = chatBodies(app).find((body) => body.includes("You chose merge"));
  expect(afterMerge).toContain("merged acme/app#42 at abc123");
  // The fake logged the exact `gh pr merge` it was asked to run.
  const state = JSON.parse(await Local.request("/state", "{}"));
  const log = state.messages.map((message: { text: string }) => message.text).join("\n");
  expect(log).toContain("pr merge 42 --repo acme/app --squash --match-head-commit abc123");
  expect(state.pending).toBeNull();
  expect(state.tasks.every((task: { status: string }) => task.status === "done")).toBe(true);
});

test("merge: a red PR raises no card and the refusal reaches the model", async () => {
  const app = await openWithFakeCi(RED);
  const initial = JSON.parse(await Local.request("/state", "{}"));
  await configure(app, initial.dataDir);
  await primeFake(app);
  await watchPr(app);
  await app.waitUntil(() => app.texts().includes("Holding: CI is red."));

  expect(app.shows("id:pending-option-merge")).toBe(false);
  expect(app.shows("id:pending-approval")).toBe(false);
  const refused = chatBodies(app).find((body) => body.includes("cannot merge acme/app#42"));
  expect(refused).toContain("ci failure");
  const state = JSON.parse(await Local.request("/state", "{}"));
  expect(state.pending).toBeNull();
  expect(state.messages.some((message: { role: string; text: string }) => message.role === "tool" && message.text.includes("cannot merge acme/app#42:\n- ci failure"))).toBe(true);
});
