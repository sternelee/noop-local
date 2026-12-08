// Headless test files share one Rust core in a process. Reset the local store
// and settings before each test; run the suite with `nsh test -j 1` so files
// do not overlap.
import { Local } from "noop-core";

export async function resetLocal() {
  await Local.request("/clear", "{}");
  const state = JSON.parse(await Local.request("/state", "{}"));
  for (const pr of state.prs ?? []) {
    await Local.request("/prs/unwatch", JSON.stringify({ id: pr.id }));
  }
  for (const routine of state.routines ?? []) {
    await Local.request("/routine/delete", JSON.stringify({ id: routine.id }));
  }
  await Local.request("/memory", JSON.stringify({ text: "" }));
  await Local.request(
    "/settings",
    JSON.stringify({ display_name: "You", workspace: "", provider: "", model: "", api_base: "", api_key: "", youtrack_url: "", youtrack_token: "", locale: "zh" }),
  );
}
