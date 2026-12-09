// Layer 3: a decision card replaces binary approval. The model asks with
// ask_user; the owner picks an option or answers in their own words, and the
// choice comes back to the model as the tool result. The network is the
// headless runner's stub.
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

const QUESTION = "Merge acme/app#42 now?";
const SUMMARY = "CI is green and Dan has not replied in two days.";
const OPTION_A = "Merge now (squash)";
const OPTION_B = "Wait for Dan's review";

const askUserBlock = () =>
  "```tool\n" +
  JSON.stringify({
    tool: "ask_user",
    args: {
      question: QUESTION,
      summary: SUMMARY,
      options: [
        { id: "A", label: OPTION_A },
        { id: "B", label: OPTION_B },
      ],
      recommend: "A",
    },
  }) +
  "\n```";

const chatRequests = (app: Awaited<ReturnType<typeof open>>) =>
  app.requests().filter((r) => r.url === "https://mock.local/v1/chat/completions");

test("a decision card shows its options and the chosen one reaches the model", async () => {
  let turn = 0;
  const app = await open("./App.tsx", {
    network: {
      "POST https://mock.local/v1/chat/completions": () => {
        turn += 1;
        return {
          body: {
            choices: [{
              message: {
                role: "assistant",
                content: turn === 1 ? askUserBlock() : "Understood, I will wait for Dan.",
              },
            }],
          },
        };
      },
    },
  });
  const initial = JSON.parse(await Local.request("/state", "{}"));
  await configure(app, `${initial.dataDir}/workspace`);

  await app.press("id:nav-chat");
  await app.type("id:composer", "should I merge the PR?");
  await app.press("id:send");
  await app.waitFor("id:pending-option-A");

  const texts = app.texts();
  expect(texts).toContain(QUESTION);
  expect(texts).toContain(SUMMARY);
  expect(texts).toContain(`A · ${OPTION_A}`);
  expect(texts).toContain(`B · ${OPTION_B}`);
  expect(texts.some((text) => text.includes("推荐") || text.includes("Recommended"))).toBe(true);
  expect(app.shows("id:pending-recommended")).toBe(true);
  // It is a decision, not an approval: no Approve / Deny buttons.
  expect(app.shows("id:pending-approve")).toBe(false);
  expect(app.shows("id:pending-deny")).toBe(false);

  const waiting = JSON.parse(await Local.request("/state", "{}"));
  expect(waiting.pending.kind).toBe("question");
  expect(waiting.pending.question).toBe(QUESTION);
  expect(waiting.pending.summary).toBe(SUMMARY);
  expect(waiting.pending.options.map((option: { id: string }) => option.id)).toEqual(["A", "B"]);
  expect(waiting.pending.recommendation).toBe("A");
  expect(waiting.tasks[0].status).toBe("waiting");
  expect(waiting.messages.some((message: { role: string; text: string }) => message.role === "system" && message.text === `Needs your decision: ${QUESTION}`)).toBe(true);

  // The model recommends A; the owner picks B anyway.
  await app.press("id:pending-option-B");
  await app.waitUntil(() => app.texts().includes("Understood, I will wait for Dan."));

  const second = chatRequests(app)[1];
  expect(second?.body).toContain(`You chose B: ${OPTION_B}.`);
  expect(app.shows("id:pending-approval")).toBe(false);

  const after = JSON.parse(await Local.request("/state", "{}"));
  expect(after.pending).toBeNull();
  expect(after.tasks[0].status).toBe("done");
  expect(chatRequests(app).length).toBe(2);
});

test("a decision card takes the owner's own words as the answer", async () => {
  let turn = 0;
  const app = await open("./App.tsx", {
    network: {
      "POST https://mock.local/v1/chat/completions": () => {
        turn += 1;
        return {
          body: {
            choices: [{
              message: {
                role: "assistant",
                content: turn === 1 ? askUserBlock() : "Noted, I will ask Dan first.",
              },
            }],
          },
        };
      },
    },
  });
  const initial = JSON.parse(await Local.request("/state", "{}"));
  await configure(app, `${initial.dataDir}/workspace`);

  await app.press("id:nav-chat");
  await app.type("id:composer", "should I merge the PR?");
  await app.press("id:send");
  await app.waitFor("id:pending-answer");
  // Blank input keeps the Answer button disabled; the option buttons are the
  // only way forward until something is typed.
  expect(app.texts()).toContain("Answer");

  await app.type("id:pending-answer", "Ask Dan first, then merge.");
  await app.press("id:pending-answer-send");
  await app.waitUntil(() => app.texts().includes("Noted, I will ask Dan first."));

  const second = chatRequests(app)[1];
  expect(second?.body).toContain("Your answer: Ask Dan first, then merge.");
  expect(app.shows("id:pending-approval")).toBe(false);

  const after = JSON.parse(await Local.request("/state", "{}"));
  expect(after.pending).toBeNull();
  expect(after.tasks[0].status).toBe("done");
});
