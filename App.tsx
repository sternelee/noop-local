// Noop Local: one window, no daemon and no Worker. Every message and setting is
// read from and written to the Rust core in `ext/noop-core`; the app talks to
// nothing else. The UI deliberately stays small while the local agent runtime
// (model providers, tools, tasks, memory, routines) is built on top of this store.
import { InputStyle, mount, safeArea, Scroll, signal, Text, token, View } from "nsh";
import { Input, Link } from "nsh/base";
import { Icon as NshIcon } from "nsh-icon";
import {
  ArrowUp, ChevronLeft, Database, Folder, GitPullRequest, Info, LayoutGrid, ListTodo, MessageCircle,
  RefreshCw, Repeat, RotateCcw, ScrollText, Settings, SlidersHorizontal, Sparkles, Ticket, Trash,
} from "nsh-icon-lucide";
import { Local } from "noop-core";

type Role = "user" | "assistant" | "system" | "tool";
type Message = { id: string; ts: number; role: Role; text: string; task?: string };
type Task = { id: string; title: string; status: "active" | "waiting" | "done" | "failed" | string; created: number; updated: number; pr?: string; agent?: string };
type PrItem = { repo: string; number: number; title: string; url: string; updated: string; draft: boolean };
type PrWatch = { id: string; repo: string; number: number; title: string; url: string; agent: string; status: string; fingerprint: string; pr_updated: string; checked: number; last_task: number; note: string; reviewed_head: string; ci: string; task: string };
type Pending = { id: string; task: string; tool: string; args: Record<string, unknown>; summary: string; created: number; kind?: string; question?: string; options?: { id: string; label: string }[]; recommendation?: string | null };
type Routine = { id: string; name: string; prompt: string; updated: number };
type Settings = { display_name: string; workspace: string; provider: string; model: string; api_base: string; api_key: string; locale: string; youtrack_url?: string; youtrack_token?: string; merge_repos?: string };
type Ticket = { id: string; summary: string; state: string; updated: string; project: string; url: string; actionable?: boolean };
type State = {
  settings: Settings; messages: Message[]; tasks: Task[]; pending: Pending | null;
  memory: string; routines: Routine[]; prs: PrWatch[]; dataDir: string; version: string;
};

let booted = false;
let prTimer: ReturnType<typeof setInterval> | undefined;

const PR_AGENTS = [
  { id: "claude-code", label: "Claude Code" },
  { id: "codex", label: "Codex" },
  { id: "local", label: "Local" },
] as const;

const pad = (n: number) => String(n).padStart(2, "0");
const clock = (ts: number) => {
  const d = new Date(ts);
  return `${pad(d.getHours())}:${pad(d.getMinutes())}`;
};
const dayKey = (ts: number) => {
  const d = new Date(ts);
  return `${d.getFullYear()}-${d.getMonth()}-${d.getDate()}`;
};

type Block = { id: string; kind: "text" | "code"; body: string };
function blocksOf(text: string): Block[] {
  const blocks: Block[] = [];
  let lines: string[] = [];
  let code = false;
  const flush = () => {
    const body = lines.join("\n").replace(/^\n+|\n+$/g, "");
    if (body) blocks.push({ id: `b-${blocks.length}`, kind: code ? "code" : "text", body });
    lines = [];
  };
  for (const line of text.split("\n")) {
    if (line.trim().startsWith("```")) {
      flush();
      code = !code;
    } else {
      lines.push(line);
    }
  }
  flush();
  return blocks;
}

const PROVIDER_CHOICES = [
  { id: "anthropic", label: "Anthropic" },
  { id: "openai", label: "OpenAI" },
  { id: "ollama", label: "Ollama" },
  { id: "claude-code", label: "Claude Code" },
  { id: "codex", label: "Codex" },
] as const;

const isCliProvider = (provider?: string) =>
  ["claude-code", "codex"].includes((provider ?? "").trim().toLowerCase());

/** `claude` is the HTTP Anthropic alias, so show it as Anthropic in the picker. */
const providerChoice = (provider?: string) => {
  const value = (provider ?? "").trim().toLowerCase();
  return value === "claude" ? "anthropic" : value;
};

const prNumber = (url?: string) => url?.match(/\/pull\/(\d+)/)?.[1] ?? "";

const ICONS = {
  chat: MessageCircle,
  memory: ScrollText,
  tasks: ListTodo,
  prs: GitPullRequest,
  tickets: Ticket,
  routines: Repeat,
  settings: Settings,
  all: LayoutGrid,
  model: SlidersHorizontal,
  workspace: Folder,
  data: Database,
  about: Info,
  back: ChevronLeft,
  clear: Trash,
  retry: RotateCcw,
  send: ArrowUp,
  empty: Sparkles,
} as const;
type Glyph = keyof typeof ICONS;

const GlyphIcon = (props: { name: Glyph; size?: number; opacity?: number; weight?: number }) => (
  <NshIcon icon={ICONS[props.name]} size={props.size ?? 16} strokeWidth={props.weight ?? 1.8} style={{ opacity: props.opacity ?? 1 }} />
);

function sendButtonLook(disabled: boolean) {
  return { opacity: disabled ? 0.4 : 1, cursor: disabled ? "default" : "pointer" } as InputStyle;
}

function App() {
  const state = signal<State | null>(null);
  const tab = signal<"chat" | "tasks" | "tickets" | "prs" | "routines" | "settings">("chat");
  const draft = signal("");
  // The owner's own words on a question card. Cleared whenever the waiting
  // card changes, so it never leaks into the next one.
  const answer = signal("");
  const busy = signal(false);
  const error = signal<string | null>(null);
  const notice = signal<string | null>(null);
  const settings = signal<Settings | null>(null);
  const settingsNarrow = signal(false);
  const memory = signal("");
  const routineName = signal("");
  const routinePrompt = signal("");
  const settingsSection = signal<"all" | "model" | "workspace" | "youtrack" | "merging" | "memory" | "data" | "about">("all");
  const confirmClear = signal(false);
  const prItems = signal<PrItem[]>([]);
  const prAgents = signal<Record<string, string>>({});
  const prLoading = signal(false);
  const prPolling = signal(false);
  const prError = signal<string | null>(null);
  const ticketItems = signal<Ticket[]>([]);
  const ticketAgents = signal<Record<string, string>>({});
  const ticketLoading = signal(false);
  const ticketError = signal<string | null>(null);
  const prFilter = signal("");
  const ticketFilter = signal("");

  const filterText = (text: string, query: string) => text.toLowerCase().includes(query.trim().toLowerCase());
  const filteredPrItems = () => {
    const items = prItems();
    const query = prFilter();
    return query.trim() ? items.filter((pr) => filterText(`${pr.repo}#${pr.number} ${pr.title}`, query)) : items;
  };
  const filteredTickets = (actionable: boolean) => {
    const items = ticketItems().filter((ticket) => ticket.actionable === actionable);
    const query = ticketFilter();
    return query.trim()
      ? items.filter((ticket) => filterText(`${ticket.id} ${ticket.summary} ${ticket.state} ${ticket.project}`, query))
      : items;
  };

  const zh = () => (state()?.settings.locale ?? "zh").startsWith("zh");
  const t = (cn: string, en: string) => (zh() ? cn : en);
  const pendingBlock = () => t("先处理等待批准的操作。", "Resolve the pending approval first.");
  const pendingArg = (pending: Pending, key: string) => {
    const value = pending.args?.[key];
    return typeof value === "string" ? value : "";
  };
  const preview = (text: string, limit = 6_000) =>
    text.length > limit ? `${text.slice(0, limit)}\n… (${text.length} ${t("字符", "chars")})` : text;

  const adopt = (raw: string) => {
    const next = JSON.parse(raw) as State;
    if (next.pending?.id !== state()?.pending?.id) answer.set("");
    state.set(next);
    settings.set({ ...next.settings });
    memory.set(next.memory ?? "");
    error.set(null);
    ensurePrTimer();
  };

  async function refresh() {
    try {
      adopt(await Local.request("/startup", "{}"));
    } catch (e) {
      error.set(String(e));
    }
  }

  // Start the first read during the first render. `startup` marks tasks left
  // running by a previous process as failed before the first state is shown.
  // `effect` alone can miss the headless runner's first commit.
  if (!booted) {
    booted = true;
    void refresh();
  }

  async function send() {
    const text = draft().trim();
    if (!text || busy()) return;
    if (s()?.pending) {
      error.set(pendingBlock());
      return;
    }
    confirmClear.set(false);
    busy.set(true);
    error.set(null);
    notice.set(null);
    draft.set("");
    try {
      adopt(await Local.request("/message", JSON.stringify({ text })));
    } catch (e) {
      draft.set(text);
      error.set(String(e));
    } finally {
      busy.set(false);
    }
  }

  async function save() {
    const current = settings();
    if (!current) return;
    busy.set(true);
    error.set(null);
    notice.set(null);
    try {
      await Local.request("/settings", JSON.stringify(current));
      adopt(await Local.request("/memory", JSON.stringify({ text: memory() })));
      notice.set(t("设置与记忆已保存", "Settings and memory saved"));
    } catch (e) {
      error.set(String(e));
    } finally {
      busy.set(false);
    }
  }

  function askClear() {
    if (busy()) return;
    error.set(null);
    notice.set(null);
    confirmClear.set(true);
  }

  async function clear() {
    busy.set(true);
    error.set(null);
    notice.set(null);
    try {
      adopt(await Local.request("/clear", "{}"));
      confirmClear.set(false);
      notice.set(t("对话与任务已清空", "Chat and tasks cleared"));
    } catch (e) {
      error.set(String(e));
    } finally {
      busy.set(false);
    }
  }

  // `choice` is an option id on the waiting card ("approve" / "deny" for an
  // approval) or the owner's own words.
  async function resolve(choice: string) {
    const waiting = s()?.pending;
    if (!waiting || busy()) return;
    busy.set(true);
    error.set(null);
    notice.set(null);
    try {
      adopt(await Local.request("/approve", JSON.stringify({ id: waiting.id, choice })));
    } catch (e) {
      error.set(String(e));
    } finally {
      setBusy(false);
    }
  }

  async function saveRoutine() {
    const name = routineName().trim();
    const prompt = routinePrompt().trim();
    if (!prompt || busy()) return;
    busy.set(true);
    error.set(null);
    notice.set(null);
    try {
      adopt(await Local.request("/routine", JSON.stringify({ name, prompt })));
      routineName.set("");
      routinePrompt.set("");
      notice.set(t("例行已保存", "Routine saved"));
    } catch (e) {
      error.set(String(e));
    } finally {
      setBusy(false);
    }
  }

  async function removeRoutine(id: string) {
    if (busy()) return;
    busy.set(true);
    error.set(null);
    try {
      adopt(await Local.request("/routine/delete", JSON.stringify({ id })));
    } catch (e) {
      error.set(String(e));
    } finally {
      setBusy(false);
    }
  }

  async function runRoutine(routine: Routine) {
    if (busy()) return;
    if (s()?.pending) {
      error.set(pendingBlock());
      return;
    }
    confirmClear.set(false);
    busy.set(true);
    error.set(null);
    notice.set(null);
    try {
      adopt(await Local.request("/message", JSON.stringify({ text: routine.prompt })));
      tab.set("chat");
    } catch (e) {
      error.set(String(e));
    } finally {
      setBusy(false);
    }
  }

  async function retryTask(id: string) {
    if (busy()) return;
    if (s()?.pending) {
      error.set(pendingBlock());
      return;
    }
    confirmClear.set(false);
    busy.set(true);
    error.set(null);
    notice.set(null);
    try {
      adopt(await Local.request("/retry", JSON.stringify({ task: id })));
      tab.set("chat");
    } catch (e) {
      error.set(String(e));
    } finally {
      setBusy(false);
    }
  }

  const prAgentOf = (url: string) => prAgents()[url] ?? "claude-code";

  function ensurePrTimer() {
    const hasWatches = (s()?.prs.length ?? 0) > 0;
    if (hasWatches && !prTimer) {
      prTimer = setInterval(() => void pollWatched(), 60_000);
    }
    if (!hasWatches && prTimer) {
      clearInterval(prTimer);
      prTimer = undefined;
    }
  }

  async function loadInbox() {
    if (prLoading()) return;
    prLoading.set(true);
    prError.set(null);
    try {
      const raw = await Local.request("/prs/inbox", "{}");
      prItems.set((JSON.parse(raw).prs ?? []) as PrItem[]);
    } catch (e) {
      prError.set(String(e));
    } finally {
      prLoading.set(false);
    }
  }

  async function takeOver(item: PrItem) {
    if (prPolling()) return;
    const agent = prAgentOf(item.url);
    prLoading.set(true);
    prError.set(null);
    try {
      adopt(await Local.request("/prs/watch", JSON.stringify({
        repo: item.repo, number: item.number, title: item.title, url: item.url,
        agent: agent === "local" ? "" : agent,
      })));
      notice.set(t("已接管，开始轮询这个 PR", "Taken over; this PR is now polled"));
      void pollWatched();
    } catch (e) {
      prError.set(String(e));
    } finally {
      prLoading.set(false);
    }
  }

  async function stopWatching(id: string) {
    prLoading.set(true);
    prError.set(null);
    try {
      adopt(await Local.request("/prs/unwatch", JSON.stringify({ id })));
      notice.set(t("已停止轮询", "Stopped polling"));
    } catch (e) {
      prError.set(String(e));
    } finally {
      prLoading.set(false);
    }
  }

  async function pollWatched() {
    if (prPolling() || !(s()?.prs.length ?? 0)) return;
    prPolling.set(true);
    prError.set(null);
    try {
      adopt(await Local.request("/prs/poll", "{}"));
    } catch (e) {
      prError.set(String(e));
    } finally {
      prPolling.set(false);
    }
  }

  async function loadTickets() {
    if (ticketLoading()) return;
    ticketLoading.set(true);
    ticketError.set(null);
    try {
      const raw = await Local.request("/tickets/inbox", "{}");
      ticketItems.set((JSON.parse(raw).tickets ?? []) as Ticket[]);
    } catch (e) {
      ticketError.set(String(e));
    } finally {
      ticketLoading.set(false);
    }
  }

  async function takeTicket(ticket: Ticket) {
    if (busy()) return;
    if (s()?.pending) {
      error.set(pendingBlock());
      return;
    }
    const agent = ticketAgents()[ticket.id] ?? "claude-code";
    confirmClear.set(false);
    busy.set(true);
    error.set(null);
    notice.set(null);
    try {
      adopt(await Local.request("/tickets/take", JSON.stringify({
        id: ticket.id, summary: ticket.summary,
        agent: agent === "local" ? "" : agent,
      })));
      notice.set(t("已接手工单，agent 开始处理", "Ticket taken over; the agent is on it"));
      tab.set("chat");
    } catch (e) {
      error.set(String(e));
    } finally {
      setBusy(false);
    }
  }

  const patch = (key: keyof Settings, value: string) =>
    settings.update((s) => (s ? { ...s, [key]: value } : s));

  const bg = token("background");
  const fg = token("foreground");
  const muted = token("muted-foreground");
  const border = token("border");
  const card = token("card");
  const sidebar = token("sidebar");
  const primary = token("primary");
  const onPrimary = token("primary-foreground");
  const secondary = token("secondary");
  const field = token("field");
  const line = token("line");
  const faint = token("faint");
  const inset = token("inset");
  const accent = () => token("accent");

  const setBusy = (value: boolean) => busy.set(value);
  const s = () => state();

  const ago = (ts: number) => {
    const minutes = Math.max(0, Math.floor((Date.now() - ts) / 60_000));
    if (minutes < 1) return t("刚刚", "now");
    if (minutes < 60) return `${minutes}${t("分钟", "m")}`;
    const hours = Math.floor(minutes / 60);
    if (hours < 24) return `${hours}${t("小时", "h")}`;
    return `${Math.floor(hours / 24)}${t("天", "d")}`;
  };

  const tabTitle = () =>
    tab() === "chat" ? t("主会话", "Channel")
      : tab() === "tasks" ? t("任务", "Tasks")
      : tab() === "prs" ? t("PR 审查", "PR review")
      : tab() === "tickets" ? t("工单", "Tickets")
      : tab() === "routines" ? t("例行", "Routines")
      : t("设置", "Settings");

  const SectionTitle = (props: { title: string; count?: number }) => (
    <View style={{ flexDirection: "row", alignItems: "center", paddingHorizontal: 10, paddingTop: 18, paddingBottom: 4 }}>
      <Text style={{ flex: 1, fontSize: 11.5, fontWeight: "500", color: muted }}>{props.title}</Text>
      {props.count ? <Text style={{ fontSize: 11, color: faint, fontVariant: ["tabular-nums"] }}>{props.count}</Text> : null}
    </View>
  );

  const PageIntro = (props: { title: string; subtitle: string }) => (
    <View style={{ paddingTop: 18, paddingBottom: 4, gap: 4 }}>
      <Text style={{ fontSize: 18, fontWeight: "600", color: fg }}>{props.title}</Text>
      <Text style={{ fontSize: 13, color: muted, lineHeight: 19 }}>{props.subtitle}</Text>
    </View>
  );

  const showSection = (section: "model" | "workspace" | "youtrack" | "merging" | "memory" | "data" | "about") =>
    settingsSection() === "all" || settingsSection() === section;

  const settingsTitle = () =>
    settingsSection() === "model" ? t("模型", "Model")
      : settingsSection() === "workspace" ? t("工作区", "Workspace")
      : settingsSection() === "youtrack" ? t("YouTrack", "YouTrack")
      : settingsSection() === "merging" ? t("合并", "Merging")
      : settingsSection() === "memory" ? t("长期记忆", "Long-term memory")
      : settingsSection() === "data" ? t("本地数据", "Local data")
      : settingsSection() === "about" ? t("关于", "About")
      : t("概览", "Overview");

  const settingsSubtitle = () =>
    settingsSection() === "model" ? t("选择谁来回复：API Provider，或本机已登录的 CLI。", "Choose who replies: an API provider or a CLI already logged in here.")
      : settingsSection() === "workspace" ? t("agent 的文件工具以这里为根；shell 命令需要你逐次批准。", "The agent's file tools use this root; shell commands need your approval each time.")
      : settingsSection() === "youtrack" ? t("读取分配给你的工单；评论和状态修改需要你批准。", "Reads the tickets assigned to you; comments and state changes wait for your approval.")
      : settingsSection() === "merging" ? t("agent 只能在列出的仓库里提议合并，且每次都由你在卡片上决定。", "The agent may propose merges only in the listed repos, and you decide each one on a card.")
      : settingsSection() === "memory" ? t("每次请求都会带上这些参考信息。", "These notes travel with every request as reference.")
      : settingsSection() === "data" ? t("数据保存在本机；没有账号或云端同步；模型请求会发给你选择的 Provider。", "Data is stored here; no account or cloud sync; model requests go to the provider you choose.")
      : settingsSection() === "about" ? t("Noop Local 的版本与运行方式。", "The version and shape of Noop Local.")
      : t("全部配置都在客户端内完成，不读写命令行的配置文件。", "Everything is configured in the app; no command-line config files.");

  const SettingsNav = (props: { id: "all" | "model" | "workspace" | "youtrack" | "merging" | "memory" | "data" | "about"; label: string; glyph: Glyph }) => (
    <View
      role="button"
      testID={`settings-nav-${props.id}`}
      accessibilityLabel={props.label}
      onPress={() => {
        confirmClear.set(false);
        settingsSection.set(props.id);
      }}
      hoverStyle={{ backgroundColor: token("accent") }}
      style={{
        flexDirection: "row", alignItems: "center", gap: 8,
        paddingHorizontal: 10, paddingVertical: 7, borderRadius: 8,
        backgroundColor: settingsSection() === props.id ? token("accent") : "transparent",
      }}
    >
      <GlyphIcon name={props.glyph} size={15} opacity={settingsSection() === props.id ? 1 : 0.58} />
      <Text style={{ flex: 1, fontSize: 13, fontWeight: settingsSection() === props.id ? "500" : "400", color: fg }}>{props.label}</Text>
    </View>
  );

  const timeline = () => {
    const messages = s()?.messages ?? [];
    return messages.map((message, index) => ({
      message,
      divider: index === 0 || dayKey(message.ts) !== dayKey(messages[index - 1]!.ts),
    }));
  };

  const dayLabel = (ts: number) => {
    const day = new Date(ts);
    const today = new Date();
    if (dayKey(ts) === dayKey(today.getTime())) return t("今天", "Today");
    return `${day.getMonth() + 1}/${day.getDate()}`;
  };

  const agentLabel = (agent?: string) =>
    agent === "claude-code" ? "Claude Code" : agent === "codex" ? "Codex" : agent ? agent : t("当前 Provider", "Current provider");

  const statusColor = (status: string) =>
    status === "waiting" ? token("warn") : status === "failed" ? token("destructive") : status === "active" ? token("info") : token("up");

  const Avatar = (props: { role: Role }) => {
    const mine = props.role === "user";
    const letter = mine ? (settings()?.display_name?.trim()?.[0] ?? "Y").toUpperCase() : "N";
    return (
      <View style={{
        width: 28, height: 28, borderRadius: 14, alignItems: "center", justifyContent: "center",
        backgroundColor: mine ? primary : accent(),
        borderWidth: mine ? 0 : 1, borderColor: border,
      }}>
        <Text style={{ fontSize: 11.5, fontWeight: "700", color: mine ? onPrimary : fg }}>{letter}</Text>
      </View>
    );
  };


  const NavItem = (props: { id: "chat" | "tasks" | "prs" | "tickets" | "routines" | "settings"; label: string; glyph: Glyph; count?: number; onPress?: () => void }) => (
    <View
      role="button"
      testID={`nav-${props.id}`}
      accessibilityLabel={props.label}
      onPress={() => {
        notice.set(null);
        confirmClear.set(false);
        tab.set(props.id);
        props.onPress?.();
      }}
      hoverStyle={{ backgroundColor: token("accent") }}
      style={{
        minHeight: 34, flexDirection: "row", alignItems: "center", gap: 10,
        paddingHorizontal: 10, borderRadius: 8,
        backgroundColor: tab() === props.id ? token("accent") : "transparent",
      }}
    >
      <GlyphIcon name={props.glyph} size={16} opacity={tab() === props.id ? 1 : 0.58} />
      <Text style={{ flex: 1, fontSize: 14, fontWeight: tab() === props.id ? "500" : "400", color: fg }}>{props.label}</Text>
      {props.count ? (
        <Text style={{ fontSize: 11, color: muted, fontVariant: ["tabular-nums"] }}>{props.count}</Text>
      ) : null}
    </View>
  );

  const Button = (props: { label: string; onPress: () => void; primary?: boolean; disabled?: boolean; testID?: string }) => (
    <View
      role="button"
      testID={props.testID}
      accessibilityLabel={props.label}
      onPress={() => !props.disabled && props.onPress()}
      hoverStyle={props.disabled ? undefined : { opacity: 0.86 }}
      activeStyle={props.disabled ? undefined : { opacity: 0.72 }}
      style={{
        minHeight: 32,
        paddingHorizontal: 12,
        alignItems: "center",
        justifyContent: "center",
        borderRadius: 8,
        borderWidth: props.primary ? 0 : 1,
        borderColor: border,
        backgroundColor: props.primary ? primary : field,
        opacity: props.disabled ? 0.45 : 1,
      }}
    >
      <Text style={{ fontSize: 13, fontWeight: "500", color: props.primary ? onPrimary : fg }}>{props.label}</Text>
    </View>
  );

  const IconButton = (props: { glyph: Glyph; label: string; onPress: () => void; disabled?: boolean; testID?: string }) => (
    <View
      role="button"
      testID={props.testID}
      accessibilityLabel={props.label}
      accessibilityState={{ disabled: !!props.disabled }}
      onPress={() => !props.disabled && props.onPress()}
      hoverStyle={props.disabled ? undefined : { backgroundColor: token("accent") }}
      activeStyle={props.disabled ? undefined : { opacity: 0.7 }}
      style={{ width: 28, height: 28, borderRadius: 7, alignItems: "center", justifyContent: "center", opacity: props.disabled ? 0.4 : 1 }}
    >
      <GlyphIcon name={props.glyph} size={16} opacity={0.62} />
    </View>
  );

  const Field = (props: { label: string; value: string; placeholder?: string; hint?: string; masked?: boolean; multiline?: boolean; testID?: string; onChange: (value: string) => void }) => (
    <View style={{ gap: 6 }}>
      <Text style={{ fontSize: 12.5, fontWeight: "600", color: fg }}>{props.label}</Text>
      <Input
        testID={props.testID}
        value={props.value}
        placeholder={props.placeholder}
        masked={props.masked}
        multiline={props.multiline}
        onChange={({ value }) => props.onChange(value)}
        style={{
          minHeight: props.multiline ? 120 : 36,
          paddingHorizontal: 10,
          borderRadius: 8,
          borderWidth: 1,
          borderColor: border,
          backgroundColor: field,
          color: fg,
          fontSize: 13.5,
        }}
      />
      {props.hint ? <Text style={{ fontSize: 11.5, color: muted }}>{props.hint}</Text> : null}
    </View>
  );

  const FilterInput = (props: { testID: string; value: () => string; onChange: (value: string) => void; placeholder: string }) => (
    <Input
      testID={props.testID}
      value={props.value()}
      placeholder={props.placeholder}
      onChange={({ value }) => props.onChange(value)}
      style={{
        width: 260,
        minHeight: 30,
        paddingHorizontal: 10,
        borderRadius: 8,
        borderWidth: 1,
        borderColor: border,
        backgroundColor: field,
        color: fg,
        fontSize: 12.5,
      }}
    />
  );


  const ErrorNote = () =>
    error() ? (
      <View selectable style={{ padding: 10, borderRadius: 8, backgroundColor: token("destructive-tint") }}>
        <Text style={{ fontSize: 12, color: token("destructive") }}>{error()}</Text>
      </View>
    ) : null;

  const ClearConfirm = () => (
    <View
      testID="clear-confirm"
      style={{
        padding: 14,
        borderRadius: 10,
        borderWidth: 1,
        borderColor: token("destructive"),
        backgroundColor: token("destructive-tint"),
        gap: 10,
      }}
    >
      <Text style={{ fontSize: 12.5, fontWeight: "700", color: token("destructive") }}>{t("确定清空？", "Clear everything?")}</Text>
      <Text style={{ fontSize: 12.5, color: fg, lineHeight: 19 }}>
        {t(
          "会删除全部消息、任务和待审批项，无法撤销。",
          "This deletes all messages, tasks and pending approvals. It cannot be undone.",
        )}
      </Text>
      <View style={{ flexDirection: "row", flexWrap: "wrap", gap: 8 }}>
        <Button label={t("确认清空", "Clear everything")} onPress={() => void clear()} disabled={busy()} testID="clear-confirm-yes" />
        <Button label={t("取消", "Cancel")} onPress={() => confirmClear.set(false)} testID="clear-cancel" />
      </View>
    </View>
  );

  const ApprovalCard = (props: { pending: Pending }) => {
    const pending = props.pending;
    const isQuestion = pending.kind === "question";
    const isWrite = pending.tool === "write_file";
    const isShell = pending.tool === "run_shell";
    const isComment = pending.tool === "youtrack_comment";
    const isState = pending.tool === "youtrack_state";
    const path = pendingArg(pending, "path");
    const content = pendingArg(pending, "content");
    const command = pendingArg(pending, "command");
    const cwd = pendingArg(pending, "cwd") || ".";
    const commentText = pendingArg(pending, "text");
    const targetState = pendingArg(pending, "state");
    const showDetail = isWrite || isShell || isComment;
    const body = isWrite
      ? content || t("（空文件）", "(empty file)")
      : isComment ? commentText : command || t("（空命令）", "(empty command)");
    const detailLabel = isWrite ? t("将写入文件", "Will write file") : isShell ? t("将运行命令", "Will run command") : t("将发表评论", "Will post comment");
    return (
      <View
        testID="pending-approval"
        style={{
          marginHorizontal: 20,
          marginBottom: 10,
          padding: 14,
          borderRadius: 10,
          borderWidth: 1,
          borderColor: token("warn"),
          backgroundColor: token("warn-tint"),
          gap: 10,
        }}
      >
        <Text style={{ fontSize: 12.5, fontWeight: "700", color: token("warn") }}>{isQuestion ? t("需要你决定", "Your decision") : t("需要你批准", "Approval needed")}</Text>
        {isQuestion ? (
          <>
            <View selectable>
              <Text testID="pending-question" style={{ fontSize: 13.5, fontWeight: "700", color: fg, lineHeight: 19 }}>{pending.question || pending.summary}</Text>
            </View>
            {pending.summary ? (
              <View selectable>
                <Text testID="pending-summary" style={{ fontSize: 13, color: muted, lineHeight: 19 }}>{pending.summary}</Text>
              </View>
            ) : null}
            <View style={{ flexDirection: "row", flexWrap: "wrap", alignItems: "center", gap: 8 }}>
              <Each of={pending.options ?? []} key={(option) => option.id}>
                {(item) => {
                  const option = item();
                  const recommended = !!pending.recommendation && pending.recommendation === option.id;
                  return (
                    <Button
                      label={`${option.id} · ${option.label}`}
                      onPress={() => void resolve(option.id)}
                      primary={recommended}
                      disabled={busy()}
                      testID={`pending-option-${option.id}`}
                    />
                  );
                }}
              </Each>
              {pending.recommendation ? (
                <View testID="pending-recommended" style={{ paddingHorizontal: 6, paddingVertical: 2, borderRadius: 5, backgroundColor: token("info-tint") }}>
                  <Text style={{ fontSize: 10.5, fontWeight: "600", color: token("info") }}>{t("推荐", "Recommended")}</Text>
                </View>
              ) : null}
            </View>
            <View style={{ flexDirection: "row", alignItems: "center", gap: 8 }}>
              <Input
                testID="pending-answer"
                value={answer()}
                placeholder={t("或直接回答…", "Or answer in your own words…")}
                onChange={({ value }) => answer.set(value)}
                style={{ flex: 1, minHeight: 32, paddingHorizontal: 10, borderRadius: 8, borderWidth: 1, borderColor: border, backgroundColor: field, color: fg, fontSize: 13 }}
              />
              <Button label={t("回答", "Answer")} onPress={() => void resolve(answer().trim())} disabled={busy() || !answer().trim()} testID="pending-answer-send" />
            </View>
          </>
        ) : (
          <>
        <View selectable><Text style={{ fontSize: 13, color: fg, lineHeight: 19 }}>{pending.summary}</Text></View>
        {isState ? (
          <View testID="pending-state" style={{ gap: 4 }}>
            <Text style={{ fontSize: 11.5, fontWeight: "600", color: muted }}>{t("将修改状态为", "Will move the ticket to")}</Text>
            <Text style={{ fontSize: 13, color: fg }}>{targetState || "?"}</Text>
          </View>
        ) : null}
        {showDetail ? (
          <View testID="pending-detail" style={{ gap: 6, padding: 10, borderRadius: 8, borderWidth: 1, borderColor: token("warn"), backgroundColor: bg }}>
            <Text style={{ fontSize: 11.5, fontWeight: "600", color: muted }}>
              {detailLabel}
              {isWrite && path ? ` · ${path}` : ""}
            </Text>
            <Scroll style={{ maxHeight: 220 }}>
              <View selectable>
                <Text testID="pending-content" style={{ fontFamily: "monospace", fontSize: 12, lineHeight: 18, color: fg }}>
                  {preview(body, 20_000)}
                </Text>
              </View>
            </Scroll>
            {isShell ? (
              <Text testID="pending-cwd" style={{ fontSize: 11.5, color: muted }}>{t("目录", "Directory")}: {cwd}</Text>
            ) : null}
            {isComment ? (
              <Text style={{ fontSize: 11.5, color: muted, lineHeight: 17 }}>
                {t("评论将原样发表到工单。", "The comment is posted to the ticket as-is.")}
              </Text>
            ) : null}
            {isWrite ? (
              <Text style={{ fontSize: 11.5, color: muted, lineHeight: 17 }}>
                {t("内容将原样写入；已有文件会被覆盖。", "The content is written as-is; an existing file is overwritten.")}
              </Text>
            ) : null}
          </View>
        ) : null}
        <View style={{ flexDirection: "row", flexWrap: "wrap", gap: 8 }}>
          <Button label={t("批准", "Approve")} onPress={() => void resolve("approve")} primary testID="pending-approve" disabled={busy()} />
          <Button label={t("拒绝", "Deny")} onPress={() => void resolve("deny")} testID="pending-deny" disabled={busy()} />
        </View>
          </>
        )}
      </View>
    );
  };

  const TicketRow = (props: { ticket: Ticket }) => {
    const ticket = props.ticket;
    // Read inside the attribute expressions below, not once here: NSH re-runs
    // an expression only when a signal it reads changes.
    const picked = () => ticketAgents()[ticket.id] ?? "claude-code";
    return (
      <View testID={`ticket-item-${ticket.id}`} style={{ padding: 12, borderRadius: 10, borderWidth: 1, borderColor: line, backgroundColor: field, gap: 8 }}>
        <View style={{ flexDirection: "row", alignItems: "center", gap: 8 }}>
          <Text style={{ fontSize: 11, color: muted, fontFamily: "monospace" }}>{ticket.id}</Text>
          {ticket.state ? (
            <View style={{ paddingHorizontal: 6, paddingVertical: 2, borderRadius: 5, backgroundColor: ticket.actionable ? token("info-tint") : inset }}>
              <Text style={{ fontSize: 10.5, fontWeight: "600", color: ticket.actionable ? token("info") : muted }}>{ticket.state}</Text>
            </View>
          ) : null}
          <Text style={{ fontSize: 10.5, color: faint }}>{ticket.project}</Text>
          <View style={{ flex: 1 }} />
          <Text style={{ fontSize: 10.5, color: faint }}>{ticket.updated.replace("T", " ").slice(0, 16)}</Text>
        </View>
        <Link testID={`ticket-title-${ticket.id}`} href={ticket.url} title={ticket.url} hoverStyle={{ opacity: 0.72 }} accessibilityHint={t("在浏览器中打开", "Opens in the browser")}>
          <Text style={{ fontSize: 13.5, fontWeight: "500", color: fg, lineHeight: 19, textDecorationLine: "underline", textDecorationColor: token("accent"), textUnderlineOffset: 3 }}>{ticket.summary}</Text>
        </Link>
        <View style={{ flexDirection: "row", flexWrap: "wrap", alignItems: "center", gap: 6 }}>
          <Text style={{ fontSize: 11, color: muted }}>{t("指定 agent", "Agent")}</Text>
          <Each of={PR_AGENTS} key={(choice) => choice.id}>
            {(item) => {
              const agent = item();
              const active = () => picked() === agent.id;
              return (
                <View
                  role="button"
                  testID={`ticket-agent-${ticket.id}-${agent.id}`}
                  accessibilityLabel={agent.label}
                  onPress={() => ticketAgents.update((all) => ({ ...all, [ticket.id]: agent.id }))}
                  hoverStyle={{ opacity: 0.86 }}
                  style={{ minHeight: 26, justifyContent: "center", paddingHorizontal: 8, borderRadius: 7, borderWidth: 1, borderColor: active() ? primary : line, backgroundColor: active() ? primary : inset }}
                >
                  <Text style={{ fontSize: 11, fontWeight: "500", color: active() ? onPrimary : fg }}>{agent.label}</Text>
                </View>
              );
            }}
          </Each>
          <View style={{ flex: 1 }} />
          <Button label={t("接手", "Take over")} onPress={() => void takeTicket(ticket)} disabled={ticketLoading() || busy()} testID={`ticket-take-${ticket.id}`} />
        </View>
      </View>
    );
  };

  return (
    <View style={{ flex: 1, flexDirection: "row", backgroundColor: bg, paddingTop: safeArea().top }}>
      <View style={{ width: 268, paddingHorizontal: 10, paddingTop: 10, paddingBottom: 8, backgroundColor: sidebar }}>
        <View style={{ flexDirection: "row", alignItems: "center", gap: 10, paddingHorizontal: 10, paddingTop: 4, paddingBottom: 12 }}>
          <View style={{ width: 24, height: 24, borderRadius: 7, backgroundColor: primary }}>
            <View style={{ position: "absolute", right: -2, bottom: -2, width: 8, height: 8, borderRadius: 4, backgroundColor: token("up"), borderWidth: 2, borderColor: sidebar }} />
          </View>
          <View style={{ flex: 1, gap: 1 }}>
            <Text style={{ fontSize: 15, fontWeight: "600", color: fg }}>Noop</Text>
            <Text style={{ fontSize: 10.5, color: muted }}>{t("本地 · 无 Worker", "Local · no Worker")}</Text>
          </View>
        </View>

        <Scroll style={{ flex: 1 }}>
        <View style={{ gap: 1 }}>
        <NavItem id="chat" label={t("主会话", "Channel")} glyph="chat" />
        <View
          role="button"
          testID="nav-memory"
          accessibilityLabel={t("记忆", "Memory")}
          onPress={() => { notice.set(null); tab.set("settings"); settingsSection.set("memory"); }}
          hoverStyle={{ backgroundColor: token("accent") }}
          style={{ flexDirection: "row", alignItems: "center", gap: 9, paddingHorizontal: 10, paddingVertical: 7, borderRadius: 8 }}
        >
          <GlyphIcon name="memory" size={16} opacity={0.58} />
          <Text style={{ flex: 1, fontSize: 14, color: fg }}>{t("记忆", "Memory")}</Text>
        </View>

        <SectionTitle title={t("待你决定", "Needs your decision")} />
        {s()?.pending ? (
          <View
            role="button"
            testID="side-pending"
            onPress={() => { notice.set(null); tab.set("chat"); }}
            hoverStyle={{ backgroundColor: token("warn-tint") }}
            style={{ paddingHorizontal: 10, paddingVertical: 7, borderRadius: 8, gap: 2 }}
          >
            <Text style={{ fontSize: 12, color: fg, numberOfLines: 1 }}>{s()!.pending!.kind === "question" ? s()!.pending!.question : s()!.pending!.summary}</Text>
            <Text style={{ fontSize: 10, color: muted }}>{s()!.pending!.task} · {s()!.pending!.kind === "question" ? t("等待决定", "waiting") : t("等待批准", "waiting")}</Text>
          </View>
        ) : (
          <Text style={{ paddingHorizontal: 10, paddingVertical: 4, fontSize: 11.5, color: faint }}>{t("没有待办，agent 在自己推进", "Nothing to decide; the agent is working")}</Text>
        )}

        {s()?.tasks.filter((task) => task.status === "active").length ? (
          <>
            <SectionTitle title={t("进行中", "In progress")} count={s()!.tasks.filter((task) => task.status === "active").length} />
            <Each of={s()!.tasks.filter((task) => task.status === "active").slice().reverse().slice(0, 4)} key={(task) => task.id}>
              {(item) => {
                const task = item();
                return (
                  <View
                    role="button"
                    testID={`side-task-${task.id}`}
                    onPress={() => { notice.set(null); tab.set("tasks"); }}
                    hoverStyle={{ backgroundColor: token("accent") }}
                    style={{ flexDirection: "row", alignItems: "center", gap: 8, paddingHorizontal: 10, paddingVertical: 6, borderRadius: 8 }}
                  >
                    <View style={{ width: 6, height: 6, borderRadius: 3, backgroundColor: statusColor(task.status) }} />
                    <Text style={{ flex: 1, fontSize: 12, color: muted, numberOfLines: 1 }}>{task.title}</Text>
                    <Text style={{ fontSize: 9.5, color: faint }}>{ago(task.updated)}</Text>
                  </View>
                );
              }}
            </Each>
          </>
        ) : null}

        {s()?.tasks.filter((task) => task.status === "waiting").length ? (
          <>
            <SectionTitle title={t("排队", "Queued")} count={s()!.tasks.filter((task) => task.status === "waiting").length} />
            <Each of={s()!.tasks.filter((task) => task.status === "waiting").slice().reverse().slice(0, 5)} key={(task) => task.id}>
              {(item) => {
                const task = item();
                return (
                  <View
                    role="button"
                    testID={`side-queue-${task.id}`}
                    onPress={() => { notice.set(null); tab.set("tasks"); }}
                    hoverStyle={{ backgroundColor: token("accent") }}
                    style={{ flexDirection: "row", alignItems: "center", gap: 8, paddingHorizontal: 10, paddingVertical: 6, borderRadius: 8 }}
                  >
                    <View style={{ width: 6, height: 6, borderRadius: 3, backgroundColor: statusColor(task.status) }} />
                    <Text style={{ flex: 1, fontSize: 12, color: muted, numberOfLines: 1 }}>{task.title}</Text>
                    <Text style={{ fontSize: 9.5, color: faint }}>{t("等待", "waiting")}</Text>
                  </View>
                );
              }}
            </Each>
          </>
        ) : null}

        {s()?.tasks.filter((task) => task.status === "done" || task.status === "failed").length ? (
          <>
            <SectionTitle title={t("最近", "Recent")} />
            <Each of={s()!.tasks.filter((task) => task.status === "done" || task.status === "failed").slice().reverse().slice(0, 4)} key={(task) => task.id}>
              {(item) => {
                const task = item();
                return (
                  <View
                    role="button"
                    testID={`side-recent-${task.id}`}
                    onPress={() => { notice.set(null); tab.set("tasks"); }}
                    hoverStyle={{ backgroundColor: token("accent") }}
                    style={{ flexDirection: "row", alignItems: "center", gap: 8, paddingHorizontal: 10, paddingVertical: 6, borderRadius: 8 }}
                  >
                    <View style={{ width: 6, height: 6, borderRadius: 3, backgroundColor: statusColor(task.status) }} />
                    <Text style={{ flex: 1, fontSize: 12, color: muted, numberOfLines: 1 }}>{task.title}</Text>
                    <Text style={{ fontSize: 9.5, color: faint }}>{ago(task.updated)}</Text>
                  </View>
                );
              }}
            </Each>
          </>
        ) : null}

        <Text style={{ paddingHorizontal: 10, paddingTop: 18, paddingBottom: 4, fontSize: 11.5, fontWeight: "500", color: muted }}>
          {t("工具", "Tools")}
        </Text>
        <NavItem id="tasks" label={t("任务", "Tasks")} glyph="tasks" count={s()?.tasks.filter((task) => task.status === "active" || task.status === "waiting").length || undefined} />
        <NavItem id="prs" label={t("PR 审查", "PR review")} glyph="prs" count={s()?.prs.length || undefined} onPress={() => void loadInbox()} />
        <NavItem id="tickets" label={t("工单", "Tickets")} glyph="tickets" count={ticketItems().filter((ticket) => ticket.actionable).length || undefined} onPress={() => void loadTickets()} />
        <NavItem id="routines" label={t("例行", "Routines")} glyph="routines" count={s()?.routines.length || undefined} />
        <NavItem id="settings" label={t("设置", "Settings")} glyph="settings" />
        </View>
        </Scroll>

        <View style={{ gap: 5, paddingHorizontal: 10, paddingTop: 10, marginTop: 6, borderTopWidth: 1, borderColor: line }}>
          <View style={{ flexDirection: "row", alignItems: "center", gap: 6 }}>
            <View style={{ width: 6, height: 6, borderRadius: 3, backgroundColor: s()?.settings.provider ? token("up") : faint }} />
            <Text style={{ fontSize: 10.5, color: muted, numberOfLines: 1 }}>
              {s()?.settings.provider ? `${s()!.settings.provider}${s()!.settings.model ? ` / ${s()!.settings.model}` : ""}` : t("尚未配置模型", "No model")}
            </Text>
          </View>
        </View>
        <View style={{ flexDirection: "row", alignItems: "center", gap: 8, paddingHorizontal: 10, paddingTop: 10, paddingBottom: 4 }}>
          <View style={{ width: 22, height: 22, borderRadius: 11, backgroundColor: primary, alignItems: "center", justifyContent: "center" }}>
            <Text style={{ fontSize: 10, fontWeight: "700", color: onPrimary }}>{(settings()?.display_name?.trim()?.[0] ?? "Y").toUpperCase()}</Text>
          </View>
          <Text style={{ flex: 1, fontSize: 12.5, color: fg, numberOfLines: 1 }}>{settings()?.display_name || "You"}</Text>
          <Text style={{ fontSize: 9.5, color: faint }}>⌃</Text>
        </View>
      </View>

      <View style={{ flex: 1, backgroundColor: card, borderLeftWidth: 1, borderColor: line }}>
        <View style={{ height: 52, paddingHorizontal: 16, borderBottomWidth: 1, borderColor: line, flexDirection: "row", alignItems: "center", gap: 8 }}>
          {tab() !== "chat" ? (
            <View
              role="button"
              testID="back-chat"
              onPress={() => { notice.set(null); confirmClear.set(false); tab.set("chat"); }}
              hoverStyle={{ backgroundColor: token("accent") }}
              style={{ minHeight: 28, flexDirection: "row", alignItems: "center", gap: 2, paddingHorizontal: 4, borderRadius: 7 }}
            >
              <GlyphIcon name="back" size={15} opacity={0.68} />
              <Text style={{ fontSize: 13, color: muted }}>{t("主会话", "Channel")}</Text>
            </View>
          ) : null}
          <Text style={{ flex: 1, fontSize: 16, fontWeight: "500", color: fg }}>{tabTitle()}</Text>
          {tab() === "chat" && s()?.messages.length ? <IconButton glyph="clear" label={t("清空对话与任务", "Clear chat & tasks")} onPress={askClear} disabled={busy()} testID="clear" /> : null}
          <View style={{ flexDirection: "row", alignItems: "center", gap: 5 }}>
            <View style={{ width: 6, height: 6, borderRadius: 3, backgroundColor: token("up") }} />
            <Text style={{ fontSize: 12, color: muted }}>{t("实时", "Live")}</Text>
          </View>
        </View>
        <View style={{ flex: 1 }}>
        {tab() === "chat" ? (
          <View style={{ flex: 1 }}>
            <Scroll style={{ flex: 1 }}>
              <View style={{ width: "100%", maxWidth: 880, alignSelf: "center", paddingHorizontal: 24, paddingTop: 20, paddingBottom: 28, gap: 16 }}>
                {!s() ? (
                  <Text style={{ color: muted, fontSize: 13 }}>{t("正在打开本地存储…", "Opening local storage…")}</Text>
                ) : s()!.messages.length === 0 ? (
                  <View style={{ paddingTop: 72, gap: 12, alignItems: "center" }}>
                    <View style={{ width: 46, height: 46, borderRadius: 14, backgroundColor: inset, borderWidth: 1, borderColor: line, alignItems: "center", justifyContent: "center" }}>
                      <GlyphIcon name="empty" size={21} opacity={0.72} />
                    </View>
                    <Text style={{ fontSize: 20, fontWeight: "600", color: fg }}>{t("今天想做什么？", "What should we do today?")}</Text>
                    <Text style={{ fontSize: 13.5, color: muted, textAlign: "center", maxWidth: 470, lineHeight: 21 }}>
                      {t(
                        "配置模型后，agent 会读写工作区、调用工具并在这里回复。对话只保存在本机；只有发给 Provider 的请求会离开。",
                        "Once a model is configured, the agent reads and writes your workspace, uses tools and replies here. The conversation is stored here; only requests to your provider leave this machine.",
                      )}
                    </Text>
                    <View style={{ flexDirection: "row", flexWrap: "wrap", justifyContent: "center", gap: 8, paddingTop: 6 }}>
                      <Button label={t("看看工作区", "Look around")} onPress={() => draft.set(t("看看工作区里有什么，然后简要告诉我。", "Look around the workspace and give me a short summary."))} testID="suggestion-0" />
                      <Button label={t("检查项目状态", "Check the project")} onPress={() => draft.set(t("检查当前项目的状态，指出最需要注意的一件事。", "Check the state of this project and point out the one thing that needs attention."))} testID="suggestion-1" />
                      <Button label={t("整理今天", "Plan today")} onPress={() => draft.set(t("根据工作区里的内容，帮我整理今天最值得做的三件事。", "From what is in the workspace, plan the three things most worth doing today."))} testID="suggestion-2" />
                    </View>
                  </View>
                ) : (
                  <Each of={timeline()} key={(row) => row.message.id}>
                    {(item) => {
                      const { message: m, divider } = item();
                      const mine = m.role === "user";
                      const note = m.role === "tool" || m.role === "system";
                      return (
                        <View style={{ gap: 14 }}>
                          {divider ? (
                            <View style={{ alignItems: "center", paddingTop: 8 }}>
                              <Text style={{ fontSize: 11, color: faint }}>{dayLabel(m.ts)}</Text>
                            </View>
                          ) : null}
                          {note ? (
                            <View testID={`message-${m.role}`} style={{ paddingLeft: 38 }}>
                              <View selectable style={{ paddingVertical: 2 }}>
                                <Text style={{ fontSize: 13, color: muted, lineHeight: 19 }}>{m.text}</Text>
                              </View>
                            </View>
                          ) : mine ? (
                            <View testID="message-user" style={{ alignItems: "flex-end", gap: 5 }}>
                              <View selectable style={{ maxWidth: "78%", backgroundColor: accent(), paddingHorizontal: 12, paddingVertical: 8, borderRadius: 10 }}>
                                <Text style={{ color: fg, fontSize: 15, lineHeight: 22 }}>{m.text}</Text>
                              </View>
                              <Text style={{ fontSize: 10.5, color: faint }}>{clock(m.ts)}{m.task ? ` · ${m.task}` : ""}</Text>
                            </View>
                          ) : (
                            <View testID="message-assistant" style={{ flexDirection: "row", alignItems: "flex-start", gap: 10 }}>
                              <Avatar role={m.role} />
                              <View style={{ flex: 1, minWidth: 0, gap: 4 }}>
                                <View style={{ flexDirection: "row", alignItems: "center", gap: 6 }}>
                                  <Text style={{ fontSize: 13.5, fontWeight: "600", color: fg }}>Noop Local</Text>
                                  <Text style={{ fontSize: 10.5, color: faint }}>{clock(m.ts)}</Text>
                                  {m.task ? <Text style={{ fontSize: 10, color: faint }}>· {m.task}</Text> : null}
                                </View>
                                <View selectable style={{ maxWidth: 700, paddingTop: 1, gap: 8 }}>
                                  <Each of={blocksOf(m.text)} key={(block) => block.id}>
                                    {(block) => block().kind === "code" ? (
                                      <View style={{ alignSelf: "stretch", paddingHorizontal: 12, paddingVertical: 10, borderRadius: 8, borderWidth: 1, borderColor: line, backgroundColor: inset }}>
                                        <Text style={{ fontFamily: "monospace", fontSize: 12.5, lineHeight: 19, color: fg }}>{block().body}</Text>
                                      </View>
                                    ) : (
                                      <Text style={{ color: fg, fontSize: 15, lineHeight: 23 }}>{block().body}</Text>
                                    )}
                                  </Each>
                                </View>
                              </View>
                            </View>
                          )}
                        </View>
                      );
                    }}
                  </Each>
                )}
              </View>
            </Scroll>

            {error() ? (
              <View style={{ marginHorizontal: 20, marginBottom: 8, padding: 10, borderRadius: 8, backgroundColor: token("destructive-tint") }}>
                <View selectable><Text style={{ fontSize: 12, color: token("destructive") }}>{error()}</Text></View>
              </View>
            ) : null}

            {confirmClear() ? (
              <View style={{ marginHorizontal: 20, marginBottom: 10 }}>
                <ClearConfirm />
              </View>
            ) : null}

            {s()?.pending ? <ApprovalCard pending={s()!.pending!} /> : null}

            <View style={{ paddingHorizontal: 20, paddingTop: 8, paddingBottom: Math.max(12, safeArea().bottom), backgroundColor: bg }}>
              <View style={{ width: "100%", maxWidth: 880, alignSelf: "center", gap: 6 }}>
                <View style={{ flexDirection: "row", alignItems: "flex-end", gap: 8, padding: 7, paddingLeft: 14, borderRadius: 22, borderWidth: 1, borderColor: border, backgroundColor: field, boxShadow: "0 4px 16px rgba(0,0,0,0.06)" }}>
                  <Input
                    testID="composer"
                    value={draft()}
                    multiline
                    placeholder={s()?.pending ? t("先处理上方审批…", "Resolve the approval first…") : t("给 Noop 发消息…", "Message Noop…")}
                    onChange={({ value }) => draft.set(value)}
                    onSubmit={() => void send()}
                    submitBehavior="submit"
                    style={{
                      flex: 1,
                      minHeight: 30,
                      maxHeight: 160,
                      paddingVertical: 5,
                      color: fg,
                      fontSize: 15,
                      lineHeight: 22,
                    }}
                  />
                  <View
                    role="button"
                    testID="send"
                    accessibilityLabel={t("发送", "Send")}
                    accessibilityState={{ disabled: busy() || !!s()?.pending || !draft().trim() }}
                    onPress={() => void send()}
                    hoverStyle={busy() || s()?.pending || !draft().trim() ? undefined : { opacity: 0.86 }}
                    activeStyle={busy() || s()?.pending || !draft().trim() ? undefined : { opacity: 0.7 }}
                    style={{
                      width: 32,
                      height: 32,
                      borderRadius: 16,
                      alignItems: "center",
                      justifyContent: "center",
                      backgroundColor: primary,
                      ...sendButtonLook(busy() || !!s()?.pending || !draft().trim()),
                    }}
                  >
                    {busy() ? <Text style={{ fontSize: 13, fontWeight: "700", color: onPrimary }}>…</Text> : <NshIcon icon={ICONS.send.replaceAll("currentColor", "%23ffffff")} size={16} strokeWidth={2.2} />}
                  </View>
                </View>
                {s()?.pending ? (
                  <Text style={{ width: "100%", fontSize: 10.5, color: token("warn") }}>
                    {t("有操作在等待批准，先批准或拒绝后才能继续。", "An action is waiting for approval; approve or deny it to continue.")}
                  </Text>
                ) : null}
              </View>
            </View>
          </View>
        ) : tab() === "tasks" ? (
          <View style={{ flex: 1 }}>
            <Scroll style={{ flex: 1 }}>
              <View style={{ width: "100%", maxWidth: 880, alignSelf: "center", paddingHorizontal: 24, paddingBottom: 40, gap: 8 }}>
                <PageIntro title={t("全部任务", "All tasks")} subtitle={t("每次发消息都会建立一个任务；需要批准的操作会停在这里。", "Each message creates a task; actions that need approval wait for you.")} />
                <ErrorNote />
                {!s()?.tasks.length ? (
                  <Text style={{ fontSize: 13, color: muted, paddingTop: 30 }}>{t("还没有任务。去对话里发第一条消息。", "No tasks yet. Send the first message in Chat.")}</Text>
                ) : (
                  <Each of={s()!.tasks.slice().reverse()} key={(task) => task.id}>
                    {(item) => {
                      const task = item();
                      const color = task.status === "waiting" ? token("warn") : task.status === "failed" ? token("destructive") : task.status === "active" ? token("info") : token("up");
                      const label = task.status === "waiting" ? t("等待批准", "Waiting") : task.status === "failed" ? t("失败", "Failed") : task.status === "active" ? t("进行中", "Active") : t("完成", "Done");
                      return (
                        <View testID={`task-${task.id}`} style={{ flexDirection: "row", alignItems: "flex-start", gap: 10, paddingVertical: 12, borderBottomWidth: 0.5, borderColor: line }}>
                          <View style={{ width: 8, height: 8, borderRadius: 4, backgroundColor: color, marginTop: 5 }} />
                          <View style={{ flex: 1, gap: 3 }}>
                            <View style={{ flexDirection: "row", alignItems: "center", gap: 8 }}>
                              <Text style={{ fontSize: 11, color: muted, fontVariant: ["tabular-nums"] }}>{task.id}</Text>
                              <Text style={{ fontSize: 11, color, fontWeight: "600" }}>{label}</Text>
                              {task.agent ? <Text style={{ fontSize: 10.5, color: token("info"), fontWeight: "600" }}>{agentLabel(task.agent)}</Text> : null}
                              <View style={{ flex: 1 }} />
                              <Text style={{ fontSize: 10.5, color: muted }}>{clock(task.updated)}</Text>
                            </View>
                            <Text style={{ fontSize: 13.5, color: fg, lineHeight: 19 }}>{task.title}</Text>
                            {task.pr ? (
                              <View testID={`task-pr-${task.id}`} selectable style={{ alignSelf: "flex-start", maxWidth: "100%", marginTop: 3, paddingHorizontal: 6, paddingVertical: 2, borderRadius: 5, backgroundColor: token("info-tint") }}>
                                <Text style={{ fontSize: 10.5, fontWeight: "600", color: token("info"), numberOfLines: 1 }}>{`PR #${prNumber(task.pr)} · ${task.pr}`}</Text>
                              </View>
                            ) : null}
                            {task.status === "failed" ? (
                              <View style={{ flexDirection: "row", marginTop: 4 }}>
                                <Button label={t("重试", "Retry")} onPress={() => void retryTask(task.id)} disabled={busy() || !!s()?.pending} testID={`retry-${task.id}`} />
                              </View>
                            ) : null}
                          </View>
                        </View>
                      );
                    }}
                  </Each>
                )}
              </View>
            </Scroll>
          </View>
        ) : tab() === "prs" ? (
          <View style={{ flex: 1 }}>
            <Scroll style={{ flex: 1 }}>
              <View style={{ width: "100%", maxWidth: 880, alignSelf: "center", paddingHorizontal: 24, paddingBottom: 40, gap: 12 }}>
                <PageIntro
                  title={t("PR 审查收件箱", "PR review inbox")}
                  subtitle={t("列出 GitHub 上请求你审查的 PR。只有你接管并指定 agent 的 PR 会持续轮询；App 关着时不会运行。", "PRs on GitHub that request your review. Only PRs you take over and assign an agent are polled; nothing runs while the app is closed.")}
                />
                <Text style={{ fontSize: 11.5, color: muted, lineHeight: 17 }}>
                  {t("Local 使用当前 Provider；Claude Code / Codex 复用本机登录。接管后先跑一次，之后每 60 秒检查。", "Local uses the current provider; Claude Code and Codex reuse their local logins. Taking over runs once, then checks every 60s.")}
                </Text>
                <View style={{ flexDirection: "row", flexWrap: "wrap", alignItems: "center", gap: 8 }}>
                  <Button label={prLoading() ? t("读取中…", "Loading…") : t("刷新 inbox", "Refresh inbox")} onPress={() => void loadInbox()} disabled={prLoading() || prPolling()} testID="pr-refresh" />
                  <Button label={prPolling() ? t("检查中…", "Checking…") : t("立即检查已接管", "Check watched now")} onPress={() => void pollWatched()} disabled={prPolling() || !(s()?.prs.length ?? 0)} testID="pr-poll" />
                  <Text style={{ fontSize: 11.5, color: muted }}>{t("App 打开时每 60 秒检查一次", "Checks every 60s while the app is open")}</Text>
                </View>
                <View style={{ flexDirection: "row", alignItems: "center", gap: 8, paddingTop: 2 }}>
                  <FilterInput testID="pr-filter" value={() => prFilter()} onChange={(v) => prFilter.set(v)} placeholder={t("搜索仓库、编号、标题…", "Search repo, number, title…")} />
                  {prFilter().trim() ? <Text style={{ fontSize: 11.5, color: muted }}>{t("匹配", "Matches")} {filteredPrItems().length}</Text> : null}
                </View>
                {prError() ? (
                  <View selectable style={{ padding: 10, borderRadius: 8, backgroundColor: token("destructive-tint") }}>
                    <Text style={{ fontSize: 12, color: token("destructive"), lineHeight: 18 }}>{prError()}</Text>
                  </View>
                ) : null}

                <Text style={{ paddingTop: 6, fontSize: 14.5, fontWeight: "600", color: fg }}>{t("待你审查", "Waiting for you")}</Text>
                {!prItems().length ? (
                  <View style={{ padding: 16, borderRadius: 10, borderWidth: 1, borderColor: line, backgroundColor: inset }}>
                    <Text style={{ fontSize: 13, color: muted, lineHeight: 19 }}>
                      {prLoading() ? t("正在读取 GitHub…", "Reading GitHub…") : t("还没有读取。点“刷新 inbox”从 gh 拉取 review-requested PR。", "Nothing loaded yet. Refresh to read review-requested PRs through gh.")}
                    </Text>
                  </View>
                ) : filteredPrItems().length ? (
                  <Each of={filteredPrItems()} key={(item) => item.url}>
                    {(item) => {
                      const pr = item();
                      // Read inside the attribute expressions below, not once here: NSH
                      // re-runs an expression only when a signal it reads changes.
                      const watched = () => s()?.prs.some((watch) => watch.id === `${pr.repo}#${pr.number}`) ?? false;
                      const picked = () => prAgentOf(pr.url);
                      return (
                        <View testID={`pr-item-${pr.number}`} style={{ padding: 12, borderRadius: 10, borderWidth: 1, borderColor: line, backgroundColor: field, gap: 8 }}>
                          <View style={{ flexDirection: "row", alignItems: "center", gap: 8 }}>
                            <Link testID={`pr-ref-${pr.number}`} href={pr.url} title={pr.url} hoverStyle={{ opacity: 0.7 }}>
                              <Text style={{ fontSize: 11, color: muted, fontFamily: "monospace" }}>{`${pr.repo}#${pr.number}`}</Text>
                            </Link>
                            {pr.draft ? <Text style={{ fontSize: 10, color: token("warn"), fontWeight: "600" }}>DRAFT</Text> : null}
                            <View style={{ flex: 1 }} />
                            <Text style={{ fontSize: 10.5, color: faint }}>{pr.updated.replace("T", " ").slice(0, 16)}</Text>
                          </View>
                          <Link testID={`pr-title-${pr.number}`} href={pr.url} title={pr.url} hoverStyle={{ opacity: 0.72 }} accessibilityHint={t("在浏览器中打开", "Opens in the browser")}>
                            <Text style={{ fontSize: 13.5, fontWeight: "500", color: fg, lineHeight: 19, textDecorationLine: "underline", textDecorationColor: token("accent"), textUnderlineOffset: 3 }}>{pr.title}</Text>
                          </Link>
                          <View style={{ flexDirection: "row", flexWrap: "wrap", alignItems: "center", gap: 6 }}>
                            <Text style={{ fontSize: 11, color: muted }}>{t("指定 agent", "Agent")}</Text>
                            <Each of={PR_AGENTS} key={(choice) => choice.id}>
                              {(choice) => {
                                const agent = choice();
                                const active = () => picked() === agent.id;
                                return (
                                  <View
                                    role="button"
                                    testID={`pr-agent-${pr.number}-${agent.id}`}
                                    accessibilityLabel={agent.label}
                                    onPress={() => prAgents.update((all) => ({ ...all, [pr.url]: agent.id }))}
                                    hoverStyle={{ opacity: 0.86 }}
                                    style={{ minHeight: 26, justifyContent: "center", paddingHorizontal: 8, borderRadius: 7, borderWidth: 1, borderColor: active() ? primary : line, backgroundColor: active() ? primary : inset }}
                                  >
                                    <Text style={{ fontSize: 11, fontWeight: "500", color: active() ? onPrimary : fg }}>{agent.label}</Text>
                                  </View>
                                );
                              }}
                            </Each>
                            <View style={{ flex: 1 }} />
                            <Button label={watched() ? t("已接管", "Watched") : t("接管", "Take over")} onPress={() => void takeOver(pr)} disabled={watched() || prLoading() || prPolling()} testID={`pr-watch-${pr.number}`} />
                          </View>
                        </View>
                      );
                    }}
                  </Each>
                ) : (
                  <View style={{ padding: 16, borderRadius: 10, borderWidth: 1, borderColor: line, backgroundColor: inset }}>
                    <Text style={{ fontSize: 13, color: muted, lineHeight: 19 }}>{t("没有匹配的 PR", "No PRs match the filter.")}</Text>
                  </View>
                )}

                <Text style={{ paddingTop: 10, fontSize: 14.5, fontWeight: "600", color: fg }}>{t("已接管", "Watched")}{s()?.prs.length ? ` · ${s()!.prs.length}` : ""}</Text>
                {!(s()?.prs.length) ? (
                  <Text style={{ fontSize: 13, color: muted, lineHeight: 19 }}>{t("还没有接管任何 PR。", "No watched PRs yet.")}</Text>
                ) : (
                  <Each of={s()!.prs} key={(watch) => watch.id}>
                    {(item) => {
                      const watch = item();
                      const color = watch.status === "error" ? token("destructive") : watch.status === "waiting" ? token("warn") : watch.status === "done" ? token("up") : token("info");
                      const label = watch.status === "waiting" ? t("等待批准", "Waiting") : watch.status === "working" ? t("处理中", "Working") : watch.status === "done" ? t("已结束", "Closed") : watch.status === "error" ? t("错误", "Error") : t("轮询中", "Watching");
                      return (
                        <View testID={`pr-watched-${watch.number}`} style={{ padding: 12, borderRadius: 10, borderWidth: 1, borderColor: line, backgroundColor: inset, gap: 6 }}>
                          <View style={{ flexDirection: "row", alignItems: "center", gap: 8 }}>
                            <View style={{ width: 7, height: 7, borderRadius: 4, backgroundColor: color }} />
                            <Link testID={`pr-watched-ref-${watch.number}`} href={watch.url} title={watch.url} hoverStyle={{ opacity: 0.7 }}>
                              <Text style={{ fontSize: 11, color: muted, fontFamily: "monospace" }}>{`${watch.repo}#${watch.number}`}</Text>
                            </Link>
                            <Text style={{ fontSize: 10.5, color, fontWeight: "600" }}>{label}</Text>
                            {watch.ci ? (
                              <Text
                                testID={`pr-ci-${watch.number}`}
                                style={{
                                  fontSize: 10,
                                  fontWeight: "600",
                                  paddingHorizontal: 6,
                                  paddingVertical: 1,
                                  borderRadius: 5,
                                  color: watch.ci === "failing" ? token("destructive") : watch.ci === "green" ? token("up") : muted,
                                  backgroundColor: watch.ci === "failing" ? token("destructive-tint") : inset,
                                }}
                              >
                                {watch.ci === "green" ? t("CI 通过", "CI green") : watch.ci === "failing" ? t("CI 失败", "CI red") : watch.ci === "pending" ? t("CI 运行中", "CI running") : t("无 CI", "No CI")}
                              </Text>
                            ) : null}
                            <View style={{ flex: 1 }} />
                            <Text style={{ fontSize: 10.5, color: muted }}>{agentLabel(watch.agent)}</Text>
                          </View>
                          <Link testID={`pr-watched-title-${watch.number}`} href={watch.url} title={watch.url} hoverStyle={{ opacity: 0.72 }} accessibilityHint={t("在浏览器中打开", "Opens in the browser")}>
                            <Text style={{ fontSize: 13.5, fontWeight: "500", color: fg, lineHeight: 19, textDecorationLine: "underline", textDecorationColor: token("accent"), textUnderlineOffset: 3 }}>{watch.title}</Text>
                          </Link>
                          {watch.note ? <Text style={{ fontSize: 11, color: muted, lineHeight: 16 }}>{watch.note}</Text> : null}
                          <View style={{ flexDirection: "row", alignItems: "center", gap: 8 }}>
                            <Text style={{ fontSize: 10.5, color: faint }}>{watch.checked ? `${t("上次检查", "Checked")} ${clock(watch.checked)}` : t("尚未检查", "Not checked yet")}</Text>
                            <View style={{ flex: 1 }} />
                            <Button label={t("停止轮询", "Stop watching")} onPress={() => void stopWatching(watch.id)} disabled={prLoading() || prPolling()} testID={`pr-stop-${watch.number}`} />
                          </View>
                        </View>
                      );
                    }}
                  </Each>
                )}
              </View>
            </Scroll>
          </View>
        ) : tab() === "tickets" ? (
          <View style={{ flex: 1 }}>
            <Scroll style={{ flex: 1 }}>
              <View style={{ width: "100%", maxWidth: 880, alignSelf: "center", paddingHorizontal: 24, paddingBottom: 40, gap: 12 }}>
                <PageIntro
                  title={t("工单收件箱", "Ticket inbox")}
                  subtitle={t("YouTrack 上分配给你且未解决的工单。接手后创建任务交给所选 agent；写文件和命令仍需你批准。", "Unresolved YouTrack tickets assigned to you. Taking one over creates a task for the chosen agent; file and shell actions still wait for your approval.")}
                />
                <View style={{ flexDirection: "row", flexWrap: "wrap", alignItems: "center", gap: 8 }}>
                  <Button label={ticketLoading() ? t("读取中…", "Loading…") : t("刷新 inbox", "Refresh inbox")} onPress={() => void loadTickets()} disabled={ticketLoading() || busy()} testID="ticket-refresh" />
                  <Text style={{ fontSize: 11.5, color: muted }}>{t("只列出分配给你的未解决工单", "Only unresolved tickets assigned to you")}</Text>
                </View>
                <View style={{ flexDirection: "row", alignItems: "center", gap: 8, paddingTop: 2 }}>
                  <FilterInput testID="ticket-filter" value={() => ticketFilter()} onChange={(v) => ticketFilter.set(v)} placeholder={t("搜索单号、标题、状态…", "Search id, title, state…")} />
                  {ticketFilter().trim() ? <Text style={{ fontSize: 11.5, color: muted }}>{t("匹配", "Matches")} {filteredTickets(true).length + filteredTickets(false).length}</Text> : null}
                </View>
                {ticketError() ? (
                  <View selectable style={{ padding: 10, borderRadius: 8, backgroundColor: token("destructive-tint") }}>
                    <Text style={{ fontSize: 12, color: token("destructive"), lineHeight: 18 }}>{ticketError()}</Text>
                    <Text style={{ fontSize: 11.5, color: muted, lineHeight: 17, paddingTop: 4 }}>{t("打开 设置 → YouTrack 填写 Token，或导出环境变量 YOUTRACK_TOKEN。", "Open Settings → YouTrack to add a token, or export the YOUTRACK_TOKEN environment variable.")}</Text>
                  </View>
                ) : null}

                <Text style={{ paddingTop: 6, fontSize: 14.5, fontWeight: "600", color: fg }}>{t("可处理", "Actionable")}{ticketItems().some((ticket) => ticket.actionable) ? ` · ${ticketItems().filter((ticket) => ticket.actionable).length}` : ""}</Text>
                {!ticketItems().length ? (
                  <View style={{ padding: 16, borderRadius: 10, borderWidth: 1, borderColor: line, backgroundColor: inset }}>
                    <Text style={{ fontSize: 13, color: muted, lineHeight: 19 }}>
                      {ticketLoading() ? t("正在读取 YouTrack…", "Reading YouTrack…") : t("还没有读取。点“刷新 inbox”拉取分配给你的未解决工单。", "Nothing loaded yet. Refresh to read your unresolved tickets from YouTrack.")}
                    </Text>
                  </View>
                ) : filteredTickets(true).length ? (
                  <Each of={filteredTickets(true)} key={(ticket) => ticket.id}>
                    {(item) => <TicketRow ticket={item()} />}
                  </Each>
                ) : ticketFilter().trim() ? (
                  <Text style={{ fontSize: 12.5, color: muted }}>{t("没有匹配的工单", "No tickets match the filter.")}</Text>
                ) : null}

                <Text style={{ paddingTop: 10, fontSize: 14.5, fontWeight: "600", color: fg }}>{t("其他未解决", "Other unresolved")}</Text>
                {filteredTickets(false).length ? (
                  <Each of={filteredTickets(false)} key={(ticket) => ticket.id}>
                    {(item) => <TicketRow ticket={item()} />}
                  </Each>
                ) : ticketFilter().trim() ? (
                  <Text style={{ fontSize: 12.5, color: muted }}>{t("没有匹配的工单", "No tickets match the filter.")}</Text>
                ) : null}
              </View>
            </Scroll>
          </View>
        ) : tab() === "routines" ? (
          <View style={{ flex: 1 }}>
            <Scroll style={{ flex: 1 }}>
              <View style={{ width: "100%", maxWidth: 880, alignSelf: "center", paddingHorizontal: 24, paddingBottom: 40, gap: 14 }}>
                <PageIntro title={t("保存的例行", "Saved routines")} subtitle={t("保存常用指令，需要时手动运行。没有后台调度，应用关着就不会跑。", "Saved prompts you run by hand. There is no background scheduler; nothing runs while the app is closed.")} />
                <ErrorNote />
                <View style={{ padding: 14, borderRadius: 10, borderWidth: 1, borderColor: border, backgroundColor: card, gap: 12 }}>
                  <Text style={{ fontSize: 13, fontWeight: "600", color: fg }}>{t("新建例行", "New routine")}</Text>
                  <Field label={t("名字（可选）", "Name (optional)")} testID="routine-name" value={routineName()} placeholder={t("例如：每日回顾", "e.g. Daily review")} onChange={(v) => routineName.set(v)} />
                  <Field label={t("指令", "Prompt")} testID="routine-prompt" value={routinePrompt()} multiline placeholder={t("运行时会作为一条消息发给 agent…", "Sent to the agent as one message when run…")} onChange={(v) => routinePrompt.set(v)} />
                  <View style={{ flexDirection: "row", alignItems: "center", gap: 10 }}>
                    <Button label={t("保存例行", "Save routine")} onPress={() => void saveRoutine()} primary disabled={busy() || !routinePrompt().trim()} testID="save-routine" />
                    {notice() ? <Text style={{ fontSize: 12, color: token("up") }}>{notice()}</Text> : null}
                  </View>
                </View>

                {!s()?.routines.length ? (
                  <Text style={{ fontSize: 13, color: muted }}>{t("还没有例行。", "No routines yet.")}</Text>
                ) : (
                  <Each of={s()!.routines} key={(routine) => routine.id}>
                    {(item) => {
                      const routine = item();
                      return (
                        <View testID={`routine-${routine.id}`} style={{ padding: 12, borderRadius: 9, borderWidth: 1, borderColor: border, backgroundColor: card, gap: 8 }}>
                          <View style={{ flexDirection: "row", alignItems: "center", gap: 8 }}>
                            <Text style={{ flex: 1, fontSize: 13.5, fontWeight: "600", color: fg }}>{routine.name}</Text>
                            <Text style={{ fontSize: 10.5, color: muted }}>{routine.id}</Text>
                          </View>
                          <Text style={{ fontSize: 12, color: muted, lineHeight: 18, numberOfLines: 3 }}>{routine.prompt}</Text>
                          <View style={{ flexDirection: "row", gap: 8 }}>
                            <Button label={t("运行", "Run")} onPress={() => void runRoutine(routine)} primary disabled={busy() || !!s()?.pending} testID={`run-${routine.id}`} />
                            <Button label={t("删除", "Delete")} onPress={() => void removeRoutine(routine.id)} disabled={busy()} testID={`delete-${routine.id}`} />
                          </View>
                        </View>
                      );
                    }}
                  </Each>
                )}
              </View>
            </Scroll>
          </View>
        ) : (
          <View
            onLayout={({ bounds }) => settingsNarrow.set(bounds.size.width < 720)}
            style={{ flex: 1, width: "100%", flexDirection: settingsNarrow() ? "column" : "row" }}
          >
            {settingsNarrow() ? null : (
              <View style={{ width: 204, minWidth: 204, maxWidth: 204, flexShrink: 0, backgroundColor: bg, borderRightWidth: 1, borderColor: line, paddingHorizontal: 10, paddingTop: 12, gap: 1 }}>
                <Text style={{ paddingHorizontal: 10, paddingBottom: 8, fontSize: 10.5, fontWeight: "600", color: faint, letterSpacing: 0.5 }}>{t("设置", "SETTINGS")}</Text>
                <SettingsNav id="all" glyph="all" label={t("全部", "All")} />
                <SettingsNav id="model" glyph="model" label={t("模型", "Model")} />
                <SettingsNav id="workspace" glyph="workspace" label={t("工作区", "Workspace")} />
                <SettingsNav id="youtrack" glyph="tickets" label="YouTrack" />
                <SettingsNav id="merging" glyph="prs" label={t("合并", "Merging")} />
                <SettingsNav id="memory" glyph="memory" label={t("长期记忆", "Memory")} />
                <SettingsNav id="data" glyph="data" label={t("本地数据", "Local data")} />
                <SettingsNav id="about" glyph="about" label={t("关于", "About")} />
              </View>
            )}

            <View style={{ flexGrow: 1, flexShrink: 1, flexBasis: 0, minWidth: 0 }}>
              <Scroll style={{ flex: 1 }}>
                <View style={{ width: "100%", maxWidth: 880, minWidth: 0, alignSelf: "center", paddingHorizontal: settingsNarrow() ? 12 : 24, paddingBottom: 40, gap: 14 }}>
                  {settingsNarrow() ? (
                    <View style={{ flexDirection: "row", flexWrap: "wrap", gap: 2, paddingTop: 10, paddingBottom: 2, borderBottomWidth: 1, borderColor: line }}>
                      <SettingsNav id="all" glyph="all" label={t("全部", "All")} />
                      <SettingsNav id="model" glyph="model" label={t("模型", "Model")} />
                      <SettingsNav id="workspace" glyph="workspace" label={t("工作区", "Workspace")} />
                      <SettingsNav id="youtrack" glyph="tickets" label="YouTrack" />
                <SettingsNav id="merging" glyph="prs" label={t("合并", "Merging")} />
                      <SettingsNav id="memory" glyph="memory" label={t("长期记忆", "Memory")} />
                      <SettingsNav id="data" glyph="data" label={t("本地数据", "Local data")} />
                      <SettingsNav id="about" glyph="about" label={t("关于", "About")} />
                    </View>
                  ) : null}

                  <PageIntro title={settingsTitle()} subtitle={settingsSubtitle()} />

                  <View style={{ flexDirection: "row", alignItems: "center", gap: 10 }}>
                    <Button label={t("保存", "Save")} onPress={() => void save()} primary disabled={busy()} testID="save" />
                    {notice() ? <Text style={{ fontSize: 12, color: token("up") }}>{notice()}</Text> : null}
                    {error() ? <View selectable style={{ flex: 1 }}><Text style={{ fontSize: 12, color: token("destructive") }}>{error()}</Text></View> : null}
                  </View>

                  {showSection("workspace") ? (
                    <View style={{ gap: 8 }}>
                      <Text style={{ fontSize: 14.5, fontWeight: "600", color: fg }}>{t("工作区", "WORKSPACE")}</Text>
                      <View style={{ padding: 14, borderRadius: 14, backgroundColor: inset, gap: 14 }}>
                        <Field label={t("你的名字", "Your name")} testID="setting-name" value={settings()?.display_name ?? ""} onChange={(v) => patch("display_name", v)} />
                        <Field
                          label={t("工作区", "Workspace")} testID="setting-workspace"
                          value={settings()?.workspace ?? ""}
                          placeholder="/Users/you/work"
                          hint={t("文件工具的根目录。run_shell 的 cwd 也在这里，但命令本身以你的用户权限运行，批准前会显示完整命令。", "File tools are rooted here. run_shell starts here too, but the command runs with your user permissions; its full command is shown before approval.")}
                          onChange={(v) => patch("workspace", v)}
                        />
                        <Field label={t("语言", "Language")} testID="setting-locale" value={settings()?.locale ?? "zh"} placeholder="zh / en" onChange={(v) => patch("locale", v)} />
                      </View>
                    </View>
                  ) : null}

                  {showSection("model") ? (
                    <View style={{ gap: 8 }}>
                      <Text style={{ fontSize: 14.5, fontWeight: "600", color: fg }}>{t("模型", "MODEL")}</Text>
                      <View style={{ padding: 14, borderRadius: 14, backgroundColor: inset, gap: 14 }}>
                        <Field
                          label={t("模型 Provider", "Model provider")} testID="setting-provider"
                          value={settings()?.provider ?? ""}
                          placeholder="anthropic / openai / ollama / claude-code / codex"
                          hint={t("API Provider，或本机已登录的 Claude Code / Codex CLI。其他名称按 OpenAI 兼容接口处理。", "An API provider, or the Claude Code / Codex CLI already logged in on this Mac. Any other name uses the OpenAI-compatible API.")}
                          onChange={(v) => patch("provider", v)}
                        />
                        <View style={{ gap: 7 }}>
                          <Text style={{ fontSize: 11.5, color: muted }}>{t("快速选择", "Quick pick")}</Text>
                          <View style={{ flexDirection: "row", flexWrap: "wrap", gap: 6 }}>
                            <Each of={PROVIDER_CHOICES} key={(choice) => choice.id}>
                              {(item) => {
                                const choice = item();
                                const active = providerChoice(settings()?.provider) === choice.id;
                                return (
                                  <View
                                    role="button"
                                    testID={`provider-${choice.id}`}
                                    accessibilityLabel={choice.label}
                                    onPress={() => patch("provider", choice.id)}
                                    hoverStyle={{ opacity: 0.86 }}
                                    activeStyle={{ opacity: 0.7 }}
                                    style={{ minHeight: 30, justifyContent: "center", paddingHorizontal: 10, borderRadius: 8, borderWidth: 1, borderColor: active ? primary : line, backgroundColor: active ? primary : field }}
                                  >
                                    <Text style={{ fontSize: 12, fontWeight: "500", color: active ? onPrimary : fg }}>{choice.label}</Text>
                                  </View>
                                );
                              }}
                            </Each>
                          </View>
                        </View>
                        <Field
                          label={isCliProvider(settings()?.provider) ? t("模型（可选）", "Model (optional)") : t("模型", "Model")}
                          testID="setting-model"
                          value={settings()?.model ?? ""}
                          placeholder={providerChoice(settings()?.provider) === "codex" ? "gpt-5-codex" : providerChoice(settings()?.provider) === "claude-code" ? "sonnet" : "claude-sonnet-4-5"}
                          onChange={(v) => patch("model", v)}
                        />
                        {isCliProvider(settings()?.provider) ? (
                          <Text style={{ fontSize: 11.5, color: muted, lineHeight: 17 }}>
                            {t("使用本机已登录的 CLI，不保存 API Key。CLI 只负责生成文字，读写文件与命令仍走 local 的审批。", "Uses the CLI already logged in on this Mac; no API key is stored. The CLI only writes text; file and shell actions still use local approvals.")}
                          </Text>
                        ) : null}
                        <View style={{ display: isCliProvider(settings()?.provider) ? "none" : "flex", gap: 14 }}>
                          <Field label={t("API Base（可选）", "API base (optional)")} testID="setting-api-base" value={settings()?.api_base ?? ""} placeholder="https://api.anthropic.com" onChange={(v) => patch("api_base", v)} />
                          <Field
                            label={t("API Key", "API key")} testID="setting-api-key"
                            value={settings()?.api_key ?? ""}
                            placeholder={t("只保存在本机", "Kept on this machine only")}
                            masked
                            hint={t("写入 settings.json（Unix 上权限 0600），只在请求你选择的 Provider 时发送。", "Written to settings.json (0600 on Unix) and sent only to the provider you choose.")}
                            onChange={(v) => patch("api_key", v)}
                          />
                        </View>
                      </View>
                    </View>
                  ) : null}

                  {showSection("youtrack") ? (
                    <View style={{ gap: 8 }}>
                      <Text style={{ fontSize: 14.5, fontWeight: "600", color: fg }}>{t("YouTrack", "YOUTRACK")}</Text>
                      <View style={{ padding: 14, borderRadius: 14, backgroundColor: inset, gap: 14 }}>
                        <Field
                          label={t("YouTrack 地址", "YouTrack URL")} testID="setting-youtrack-url"
                          value={settings()?.youtrack_url ?? ""}
                          placeholder="https://clareai.myjetbrains.com"
                          hint={t("留空使用默认地址。", "Leave empty to use the default.")}
                          onChange={(v) => patch("youtrack_url", v)}
                        />
                        <Field
                          label={t("YouTrack Token", "YouTrack token")} testID="setting-youtrack-token"
                          value={settings()?.youtrack_token ?? ""}
                          placeholder={t("只保存在本机", "Kept on this machine only")}
                          masked
                          hint={t("留空则读取环境变量 YOUTRACK_TOKEN", "Leave empty to use the YOUTRACK_TOKEN environment variable")}
                          onChange={(v) => patch("youtrack_token", v)}
                        />
                      </View>
                    </View>
                  ) : null}

                  {showSection("merging") ? (
                    <View style={{ gap: 8 }}>
                      <Text style={{ fontSize: 14.5, fontWeight: "600", color: fg }}>{t("合并", "Merging")}</Text>
                      <View style={{ padding: 14, borderRadius: 14, backgroundColor: inset, gap: 14 }}>
                        <Field
                          label={t("可合并的仓库", "Repos the agent may merge")} testID="setting-merge-repos"
                          value={settings()?.merge_repos ?? ""}
                          multiline
                          placeholder="owner/repo"
                          hint={t("每行或逗号分隔一个 owner/repo。留空 = agent 只审查，从不合并。", "One owner/repo per line or comma. Empty: the agent reviews only and never merges.")}
                          onChange={(v) => patch("merge_repos", v)}
                        />
                      </View>
                    </View>
                  ) : null}

                  {showSection("memory") ? (
                    <View style={{ gap: 8 }}>
                      <Text style={{ fontSize: 14.5, fontWeight: "600", color: fg }}>{t("长期记忆", "MEMORY")}</Text>
                      <View style={{ padding: 14, borderRadius: 14, backgroundColor: inset }}>
                        <Field
                          label={t("Noop 应该记住什么", "What Noop should remember")} testID="setting-memory"
                          value={memory()}
                          multiline
                          placeholder={t("例如：我偏好简洁的回答；项目使用 Rust。", "e.g. I prefer concise answers; my project uses Rust.")}
                          hint={t("每次请求都会作为参考发给模型，但不会发给 Worker；只保存在本机 memory.md。", "Sent to the model as reference with each request, never to a Worker; saved only in memory.md on this machine.")}
                          onChange={(v) => memory.set(v)}
                        />
                      </View>
                    </View>
                  ) : null}

                  {showSection("data") ? (
                    <View style={{ gap: 8 }}>
                      <Text style={{ fontSize: 14.5, fontWeight: "600", color: fg }}>{t("本地数据", "LOCAL DATA")}</Text>
                      <View style={{ padding: 14, borderRadius: 14, backgroundColor: inset, gap: 8 }}>
                        <View selectable><Text style={{ fontSize: 12, color: muted, lineHeight: 18 }}>{s()?.dataDir ?? "…"}</Text></View>
                        <Text style={{ fontSize: 11.5, color: muted, lineHeight: 17 }}>
                          {t("messages.jsonl 保存对话，tasks.json/pending.json 保存任务与待审批，prs.json 保存已接管的 PR，memory.md 保存长期记忆，routines.json 保存例行，settings.json 保存配置。没有 Worker、账号或云端同步。", "messages.jsonl holds the conversation; tasks.json/pending.json hold tasks and approvals; memory.md long-term memory; routines.json routines; settings.json this page. There is no Worker, account or cloud sync.")}
                        </Text>
                        <View style={{ flexDirection: "row", gap: 10, paddingTop: 2 }}>
                          <Button label={t("清空对话与任务", "Clear chat & tasks")} onPress={askClear} disabled={busy() || !s()?.messages.length} testID="clear-settings" />
                        </View>
                        {confirmClear() ? <ClearConfirm /> : null}
                      </View>
                    </View>
                  ) : null}

                  {showSection("about") ? (
                    <View style={{ gap: 8 }}>
                      <Text style={{ fontSize: 14.5, fontWeight: "600", color: fg }}>{t("关于", "ABOUT")}</Text>
                      <View style={{ padding: 14, borderRadius: 14, backgroundColor: inset, gap: 8 }}>
                        <Text style={{ fontSize: 13.5, fontWeight: "600", color: fg }}>Noop Local v{s()?.version ?? "0.2.0"}</Text>
                        <Text style={{ fontSize: 11.5, color: muted, lineHeight: 17 }}>
                          {t("一个进程内的本地 agent：没有后台守护进程、没有 Worker、没有本地 HTTP 服务。模型请求由 Rust 核心直接发出。", "A local agent in one process: no background daemon, no Worker and no local HTTP server. Model requests leave from the Rust core directly.")}
                        </Text>
                        <Text style={{ fontSize: 11.5, color: muted }}>{t("数据目录", "Data directory")}: {s()?.dataDir ?? "…"}</Text>
                      </View>
                    </View>
                  ) : null}
                </View>
              </Scroll>
            </View>
          </View>
        )}
        </View>
      </View>
    </View>
  );
}

mount(App);
