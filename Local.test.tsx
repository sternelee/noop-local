import { expect, test } from "nsh/test";
import { beforeEach } from "nsh/test";
import { resetLocal } from "./test-isolation";
import { Local } from "noop-core";

beforeEach(async () => {
  await resetLocal();
});

test("the Rust core answers a local request", async () => {
  const health = await Local.request("/health", "{}");
  expect(health).toContain('"ok":true');
  const state = await Local.request("/state", "{}");
  expect(state).toContain('"messages"');
});
