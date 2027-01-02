import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { appendInlineText, buildTable, mayContainMarkdown, parseSegments } from "./markdown";

// ---------------------------------------------------------------------------
// Connection config (persisted in localStorage; handed to every invoke).
// ---------------------------------------------------------------------------

interface Conn {
  base: string;
  token: string;
}

const CONN_KEY = "eternai.conn";
const PERSONALITY_KEY = "eternai.personality";
const THINKING_KEY = "eternai.thinking";
const COMPANION_KEY = "eternai.activeCompanion";
const DEFAULT_COMPANION_ID = "default";

interface CompanionRow {
  id: string;
  name: string;
}

let companions: CompanionRow[] = [];
let activeCompanionId =
  localStorage.getItem(COMPANION_KEY) || DEFAULT_COMPANION_ID;

/** The companion argument for every scoped invoke; "default" is the fallback. */
function companionArg(): string {
  return activeCompanionId || DEFAULT_COMPANION_ID;
}

/** Each companion keeps its own personality cache; the default one uses the
 * legacy key so an existing install carries over untouched. */
function personalityStorageKey(id: string): string {
  return id && id !== DEFAULT_COMPANION_ID
    ? `${PERSONALITY_KEY}.${id}`
    : PERSONALITY_KEY;
}

interface ImageGenerationSettings {
  model_decides: boolean;
  steps: number;
  cfg_scale: number;
  appended_text: string;
  sampler: string;
  scheduler: string;
}

const DEFAULT_IMAGE_SETTINGS: ImageGenerationSettings = {
  model_decides: true,
  steps: 20,
  cfg_scale: 7,
  appended_text: "",
  sampler: "",
  scheduler: "",
};

interface PersonalitySetting {
  value: string;
  updated_at: number;
}

// Thinking control for the desktop (high-power) model. "" means "leave the
// engine's template default alone"; the values map onto the template kwargs
// `enable_thinking` / `reasoning_effort`.
interface ThinkingSetting {
  mode: "" | "on" | "off";
  effort: "" | "xhigh" | "medium" | "low";
}

function loadConn(): Conn {
  try {
    const raw = localStorage.getItem(CONN_KEY);
    if (raw) {
      const c = JSON.parse(raw) as Partial<Conn>;
      return { base: (c.base ?? "").trim(), token: (c.token ?? "").trim() };
    }
  } catch {
    /* fall through to default */
  }
  return { base: "http://127.0.0.1:8090", token: "" };
}

let conn = loadConn();
let personality = loadPersonality();
let thinking = loadThinking();

function loadThinking(): ThinkingSetting {
  try {
    const raw = localStorage.getItem(THINKING_KEY);
    if (raw) {
      const saved = JSON.parse(raw) as Partial<ThinkingSetting>;
      const modes = ["", "on", "off"] as const;
      const efforts = ["", "xhigh", "medium", "low"] as const;
      return {
        mode: modes.includes(saved.mode as ThinkingSetting["mode"])
          ? (saved.mode as ThinkingSetting["mode"])
          : "",
        effort: efforts.includes(saved.effort as ThinkingSetting["effort"])
          ? (saved.effort as ThinkingSetting["effort"])
          : "",
      };
    }
  } catch {
    /* fall through to the engine default */
  }
  return { mode: "", effort: "" };
}

function saveThinking() {
  localStorage.setItem(THINKING_KEY, JSON.stringify(thinking));
}

function loadPersonality(): PersonalitySetting {
  try {
    const raw = localStorage.getItem(personalityStorageKey(activeCompanionId));
    if (raw) {
      const saved = JSON.parse(raw) as Partial<PersonalitySetting>;
      return {
        value: typeof saved.value === "string" ? saved.value : "",
        updated_at: Number.isSafeInteger(saved.updated_at) ? Number(saved.updated_at) : 0,
      };
    }
  } catch {
    /* fall through to the empty local default */
  }
  return { value: "", updated_at: 0 };
}

function savePersonalityLocally(setting: PersonalitySetting) {
  personality = setting;
  localStorage.setItem(
    personalityStorageKey(activeCompanionId),
    JSON.stringify(setting),
  );
}

async function syncPersonality(): Promise<PersonalitySetting> {
  const canonical = (await invoke("personality_sync", {
    conn,
    value: personality.value,
    updatedAt: personality.updated_at,
    companion: companionArg(),
  })) as PersonalitySetting;
  if (typeof canonical.value !== "string" || !Number.isSafeInteger(canonical.updated_at)) {
    throw new Error("gateway returned an invalid personality setting");
  }
  savePersonalityLocally(canonical);
  const input = document.getElementById("set-personality") as HTMLTextAreaElement | null;
  if (input && document.activeElement !== input) input.value = canonical.value;
  return canonical;
}

function saveConn() {
  localStorage.setItem(CONN_KEY, JSON.stringify(conn));
}

const imageModelDecides = document.getElementById("set-image-model-decides") as HTMLInputElement;
const imageSteps = document.getElementById("set-image-steps") as HTMLInputElement;
const imageCfgScale = document.getElementById("set-image-cfg-scale") as HTMLInputElement;
const imageAppendedText = document.getElementById("set-image-appended-text") as HTMLTextAreaElement;
const imageSampler = document.getElementById("set-image-sampler") as HTMLInputElement;
const imageScheduler = document.getElementById("set-image-scheduler") as HTMLInputElement;
const imageSettingsStatus = document.getElementById("set-image-status")!;

function showImageSettings(settings: ImageGenerationSettings) {
  imageModelDecides.checked = settings.model_decides;
  imageSteps.value = String(settings.steps);
  imageCfgScale.value = String(settings.cfg_scale);
  imageAppendedText.value = settings.appended_text;
  imageSampler.value = settings.sampler ?? "";
  imageScheduler.value = settings.scheduler ?? "";
  imageSteps.disabled = settings.model_decides;
  imageCfgScale.disabled = settings.model_decides;
}

showImageSettings(DEFAULT_IMAGE_SETTINGS);

async function refreshImageSettings() {
  imageSettingsStatus.className = "status";
  imageSettingsStatus.textContent = "Loading image generator settings…";
  try {
    const settings = (await invoke("image_settings_get", { conn })) as ImageGenerationSettings;
    showImageSettings(settings);
    imageSettingsStatus.textContent = "Settings loaded from the gateway.";
  } catch (err) {
    imageSettingsStatus.className = "status err";
    imageSettingsStatus.textContent = String(err);
  }
}

imageModelDecides.addEventListener("change", () => {
  imageSteps.disabled = imageModelDecides.checked;
  imageCfgScale.disabled = imageModelDecides.checked;
});

document.getElementById("set-image-save")!.addEventListener("click", async () => {
  const settings: ImageGenerationSettings = {
    model_decides: imageModelDecides.checked,
    steps: Number(imageSteps.value),
    cfg_scale: Number(imageCfgScale.value),
    appended_text: imageAppendedText.value,
    sampler: imageSampler.value.trim(),
    scheduler: imageScheduler.value.trim(),
  };
  imageSettingsStatus.className = "status";
  imageSettingsStatus.textContent = "Saving…";
  try {
    const saved = (await invoke("image_settings_set", { conn, settings })) as ImageGenerationSettings;
    showImageSettings(saved);
    imageSettingsStatus.className = "status ok";
    imageSettingsStatus.textContent = "Image generator settings saved to the gateway.";
  } catch (err) {
    imageSettingsStatus.className = "status err";
    imageSettingsStatus.textContent = String(err);
  }
});

// ---------------------------------------------------------------------------
// External tool servers (settings)
// ---------------------------------------------------------------------------

interface ToolServerRow {
  id: string;
  name: string;
  kind: "http" | "mcp_http" | "mcp_stdio";
  url?: string;
  command?: string;
  headers?: Record<string, string>;
  enabled: boolean;
  online?: boolean;
  error?: string;
  tools?: Array<{ name: string; description?: string }>;
}

const toolServerList = document.getElementById(
  "tool-server-list",
) as HTMLUListElement;
const tsStatus = document.getElementById("ts-status")!;
const tsId = document.getElementById("ts-id") as HTMLInputElement;
const tsName = document.getElementById("ts-name") as HTMLInputElement;
const tsKind = document.getElementById("ts-kind") as HTMLSelectElement;
const tsUrlField = document.getElementById("ts-url-field") as HTMLElement;
const tsUrl = document.getElementById("ts-url") as HTMLInputElement;
const tsCommandField = document.getElementById("ts-command-field") as HTMLElement;
const tsCommand = document.getElementById("ts-command") as HTMLInputElement;
const tsHeader = document.getElementById("ts-header") as HTMLInputElement;

let toolServers: ToolServerRow[] = [];

function setTsStatus(kind: "ok" | "err" | "", text: string) {
  tsStatus.className = kind ? `status ${kind}` : "status";
  tsStatus.textContent = text;
}

tsKind.addEventListener("change", () => {
  const stdio = tsKind.value === "mcp_stdio";
  tsUrlField.style.display = stdio ? "none" : "";
  tsCommandField.style.display = stdio ? "" : "none";
});

function renderToolServers() {
  toolServerList.replaceChildren();
  for (const s of toolServers) {
    const row = document.createElement("li");

    const toggle = document.createElement("input");
    toggle.type = "checkbox";
    toggle.checked = s.enabled;
    toggle.title = "Enabled";
    toggle.addEventListener("change", async () => {
      s.enabled = toggle.checked;
      await saveToolServers(`"${s.name}" ${s.enabled ? "enabled" : "disabled"}.`);
    });
    row.appendChild(toggle);

    const label = document.createElement("span");
    const state = s.enabled
      ? s.online
        ? `${(s.tools ?? []).length} tools`
        : "offline"
      : "disabled";
    label.textContent = `${s.name} (${s.id}) · ${s.kind}${s.enabled ? ` · ${state}` : ""}`;
    if (s.error) {
      const note = document.createElement("span");
      note.className = "hint";
      note.textContent = s.error;
      label.appendChild(document.createElement("br"));
      label.appendChild(note);
    }
    row.appendChild(label);

    const actions = document.createElement("span");
    actions.className = "row";

    const remove = document.createElement("button");
    remove.textContent = "Remove";
    remove.className = "ghost";
    remove.addEventListener("click", async () => {
      toolServers = toolServers.filter((other) => other.id !== s.id);
      await saveToolServers(`"${s.name}" removed.`);
    });
    actions.appendChild(remove);

    row.appendChild(actions);
    toolServerList.appendChild(row);
  }
}

async function saveToolServers(message: string) {
  setTsStatus("", "Saving…");
  try {
    const res = (await invoke("tool_servers_set", {
      conn,
      servers: toolServers.map((s) => ({
        id: s.id,
        name: s.name,
        kind: s.kind,
        ...(s.kind === "mcp_stdio"
          ? { command: s.command ?? "" }
          : { url: s.url ?? "" }),
            ...(s.headers && Object.keys(s.headers).length ? { headers: s.headers } : {}),
        enabled: s.enabled,
      })),
    })) as { servers: ToolServerRow[] };
    toolServers = Array.isArray(res?.servers) ? res.servers : [];
    renderToolServers();
    setTsStatus("ok", message);
  } catch (err) {
    setTsStatus("err", String(err));
  }
}

async function refreshToolServers() {
  setTsStatus("", "Loading tool servers…");
  try {
    const res = (await invoke("tool_servers_get", { conn })) as {
      servers: ToolServerRow[];
    };
    toolServers = Array.isArray(res?.servers) ? res.servers : [];
    renderToolServers();
    setTsStatus(
      "ok",
      toolServers.length
        ? "Tool servers loaded from the gateway."
        : "No external tool servers yet.",
    );
  } catch (err) {
    setTsStatus("err", String(err));
  }
}

document.getElementById("ts-add")!.addEventListener("click", async () => {
  const id = tsId.value.trim().toLowerCase();
  const kind = tsKind.value as ToolServerRow["kind"];
  if (!/^[a-z0-9][a-z0-9_-]{0,31}$/.test(id)) {
    setTsStatus("err", "The id must be 1–32 lowercase letters, digits, '-' or '_'.");
    return;
  }
  if (toolServers.some((s) => s.id === id)) {
    setTsStatus("err", "A server with that id already exists.");
    return;
  }
  const entry: ToolServerRow & Record<string, unknown> = {
    id,
    name: tsName.value.trim() || id,
    kind,
    enabled: true,
  };
  const headerLine = tsHeader.value.trim();
  if (headerLine) {
    const colon = headerLine.indexOf(":");
    if (colon <= 0) {
      setTsStatus("err", "The header must look like 'Name: value'.");
      return;
    }
    entry.headers = {
      [headerLine.slice(0, colon).trim()]: headerLine.slice(colon + 1).trim(),
    };
  }
  if (kind === "mcp_stdio") {
    entry.command = tsCommand.value.trim();
    if (!entry.command) {
      setTsStatus("err", "An MCP command server needs a command.");
      return;
    }
  } else {
    entry.url = tsUrl.value.trim();
    if (!/^https?:\/\//.test(entry.url)) {
      setTsStatus("err", "The URL must start with http:// or https://.");
      return;
    }
  }
  toolServers.push(entry);
  await saveToolServers(`"${entry.name}" added and probed.`);
  tsId.value = "";
  tsName.value = "";
  tsUrl.value = "";
  tsCommand.value = "";
  tsHeader.value = "";
});

document.getElementById("ts-refresh")!.addEventListener("click", async () => {
  setTsStatus("", "Probing tool servers…");
  try {
    const res = (await invoke("tool_servers_refresh", { conn })) as {
      servers: ToolServerRow[];
    };
    toolServers = Array.isArray(res?.servers) ? res.servers : [];
    renderToolServers();
    setTsStatus("ok", "Tool servers refreshed.");
  } catch (err) {
    setTsStatus("err", String(err));
  }
});

// ---------------------------------------------------------------------------
// The gateway is canonical; local turns remain available if recording fails.
// ---------------------------------------------------------------------------

interface ChatMessage {
  role: "system" | "user" | "assistant" | "tool";
  content: string;
  name?: string;
  tool_calls?: unknown;
  tool_call_id?: string;
  reasoning_content?: string;
}

interface StoredTurn {
  id: string;
  messages: Array<{
    role: ChatMessage["role"];
    content: string;
    name?: string | null;
    tool_calls?: string | null;
    tool_call_id?: string | null;
    reasoning_content?: string | null;
  }>;
}

const history: ChatMessage[] = [];
const pendingTurns = new Map<string, ChatMessage[]>();

// ---------------------------------------------------------------------------
// Tab switching
// ---------------------------------------------------------------------------

const tabs = Array.from(document.querySelectorAll<HTMLButtonElement>(".tab"));
const views = new Map<string, HTMLElement>(
  Array.from(document.querySelectorAll<HTMLElement>(".view")).map((v) => [
    v.id.replace("view-", ""),
    v,
  ]),
);

tabs.forEach((tab) =>
  tab.addEventListener("click", () => {
    tabs.forEach((t) => t.classList.toggle("active", t === tab));
    const name = tab.dataset.view ?? "chat";
    views.forEach((el, key) => el.classList.toggle("active", key === name));
    if (name === "journal") refreshJournal();
    if (name === "settings") {
      refreshDevices();
      void refreshPersonalityFromGateway();
      void refreshImageSettings();
      void refreshToolServers();
      void refreshMemory();
      void refreshHostStatus();
    }
    // Companions created on the phone only reach this list when refreshed.
    if (name === "settings" || name === "chat") void loadCompanions();
    if (name === "settings") void refreshSharedSettings();
  }),
);

// Re-check the companion list whenever the window regains focus, so a
// companion created on the phone shows up without a manual restart. The
// shared model settings refresh alongside: a change made on the phone
// should land here without a restart either.
window.addEventListener("focus", () => {
  void loadCompanions();
  void refreshSharedSettings();
});

// ---------------------------------------------------------------------------
// Engine status chip (poll /health via the Rust shell)
// ---------------------------------------------------------------------------

const chip = document.getElementById("engine-chip")!;
const chipLabel = document.getElementById("engine-label")!;
const modelChip = document.getElementById("model-chip")!;

function setChip(cls: string, label: string) {
  chip.className = `chip ${cls}`;
  chipLabel.textContent = label;
}

async function pollStatus() {
  if (!conn.base) {
    setChip("chip-offline", "no gateway configured");
    modelChip.textContent = "—";
    return;
  }
  try {
    const h = (await invoke("gateway_health", { conn })) as {
      engine_ready?: boolean;
      engine_ready_s?: boolean;
      waking?: boolean;
      model?: string | null;
    };
    if (h.engine_ready_s) {
      setChip("chip-online", h.waking ? "engine waking" : "engine ready");
    } else if (h.engine_ready) {
      setChip("chip-degraded", "engine loading");
    } else {
      setChip("chip-offline", "engine down");
    }
    modelChip.textContent = h.model ?? "no model";
    modelChip.title = h.model ?? "No model loaded";
  } catch {
    setChip("chip-offline", "gateway unreachable");
    modelChip.textContent = "—";
  }
}

pollStatus();
setInterval(pollStatus, 5000);

// ---------------------------------------------------------------------------
// Token speed chip
// ---------------------------------------------------------------------------

const speedChip = document.getElementById("speed-chip")!;

interface SpeedWatch {
  id: string;
  startedAt: number;
  /** Characters of assistant prose streamed so far this turn. */
  chars: number;
  timer: number;
  /** True once the engine's exact measurement replaced the estimate. */
  measured: boolean;
}
let speedWatch: SpeedWatch | null = null;

/**
 * Time excluded from the decode estimate: template rendering and prompt
 * evaluation happen before the first token, and counting them would report
 * the prompt-read latency as if it were generation speed.
 */
const SPEED_STARTUP_GRACE_MS = 400;

function speedLabel(tokens: number, seconds: number): string {
  const rate = tokens / seconds;
  if (!Number.isFinite(rate) || rate <= 0) return "— tok/s";
  return `${rate >= 100 ? rate.toFixed(0) : rate.toFixed(1)} tok/s`;
}

/** Starts the live estimate for a turn; the exact value arrives via `chat://speed`. */
function startSpeedWatch(id: string) {
  stopSpeedWatchTimer();
  speedWatch = { id, startedAt: performance.now(), chars: 0, timer: 0, measured: false };
  speedChip.hidden = false;
  speedChip.textContent = "… tok/s";
  speedChip.title = "Estimating generation speed";
  speedWatch.timer = window.setInterval(() => {
    const w = speedWatch;
    if (!w || w.measured || w.id !== id) return;
    const elapsed = performance.now() - w.startedAt - SPEED_STARTUP_GRACE_MS;
    if (elapsed < 250) return;
    // The estimate rides the same chars-per-token calibration the trim
    // window uses, so it improves as calibration samples land.
    speedChip.textContent = speedLabel(w.chars / charsPerToken(), elapsed / 1000);
  }, 500);
}

function stopSpeedWatchTimer() {
  if (speedWatch) window.clearInterval(speedWatch.timer);
}

// The shell reports the engine's own token count and decode time right
// before `chat://done`; that replaces the estimate for good.
void listen<SpeedEvent>("chat://speed", (e) => {
  const w = speedWatch;
  if (!w || e.payload.id !== w.id) return;
  w.measured = true;
  stopSpeedWatchTimer();
  const seconds = e.payload.ms / 1000;
  speedChip.textContent = speedLabel(e.payload.tokens, seconds);
  speedChip.title = `${e.payload.tokens} tokens in ${seconds.toFixed(1)}s (engine-measured)`;
});

// ---------------------------------------------------------------------------
// Chat
// ---------------------------------------------------------------------------

const chatLog = document.getElementById("chat-log")!;
const chatForm = document.getElementById("chat-form") as HTMLFormElement;
const chatInput = document.getElementById("chat-input") as HTMLTextAreaElement;
const chatSend = document.getElementById("chat-send") as HTMLButtonElement;
const chatAttach = document.getElementById("chat-attach") as HTMLButtonElement;
const chatFile = document.getElementById("chat-file") as HTMLInputElement;
const attachStrip = document.getElementById("attach-strip")!;

/**
 * A stored-image reference as it appears in a message, e.g.
 * `[[images/20260101-090000-1a2b.png]]`.
 *
 * Kept in sync with `etern_core::images`; the brackets mean prose that merely
 * mentions a path is never treated as an attachment.
 */
const IMAGE_REF = /\[\[(images\/[A-Za-z0-9./_+@~-]+)\]\]/g;

/** Data URLs already fetched, so a redrawn transcript does not re-read every PNG. */
const imageDataUrls = new Map<string, string>();
/** Paths whose fetch failed; tried once per session, then shown as a note. */
const imageFailures = new Set<string>();

/**
 * Fills `el` with `text`, replacing each image reference with the picture.
 *
 * The bytes come from the gateway through `image_fetch`, so this only works
 * while it is reachable; a reference that cannot be served degrades to a
 * caption naming the file, which is exactly what a model without vision sees.
 */
function renderMessageText(el: HTMLElement, text: string) {
  IMAGE_REF.lastIndex = 0;
  const hasImage = IMAGE_REF.test(text);
  if (!hasImage && !mayContainMarkdown(text)) {
    el.textContent = text;
    return;
  }
  // Image references may ride inside table cells, so they are resolved per
  // text segment rather than across the raw reply.
  el.replaceChildren();
  appendSegments(el, text);
}

/** Renders reply text: image references, GFM tables, and inline code. */
function appendSegments(el: HTMLElement, text: string) {
  for (const segment of parseSegments(text)) {
    if (segment.kind === "table") {
      el.appendChild(buildTable(segment.header, segment.rows));
      continue;
    }
    IMAGE_REF.lastIndex = 0;
    let last = 0;
    let match: RegExpExecArray | null;
    let plainBefore: string | null = null;
    while ((match = IMAGE_REF.exec(segment.text)) !== null) {
      plainBefore = segment.text.slice(last, match.index);
      if (plainBefore) appendInlineText(el, plainBefore);
      el.appendChild(imageElement(match[1]));
      last = match.index + match[0].length;
    }
    const tail = segment.text.slice(last);
    if (tail) appendInlineText(el, tail);
  }
}

/** One picture inside a bubble, filled in asynchronously. */
function imageElement(path: string): HTMLElement {
  const wrap = document.createElement("span");
  wrap.className = "msg-image";
  const cached = imageDataUrls.get(path);
  if (cached) {
    wrap.appendChild(picture(cached, path));
    return wrap;
  }
  if (imageFailures.has(path)) {
    wrap.textContent = `[${path}]`;
    return wrap;
  }
  wrap.textContent = "loading image…";
  invoke<{ data_url: string }>("image_fetch", { conn, path })
    .then((result) => {
      imageDataUrls.set(path, result.data_url);
      wrap.replaceChildren(picture(result.data_url, path));
    })
    .catch((err) => {
      imageFailures.add(path);
      wrap.textContent = `[${path}]`;
      wrap.title = String(err);
    });
  return wrap;
}

function picture(dataUrl: string, path: string): HTMLElement {
  const img = document.createElement("img");
  img.src = dataUrl;
  img.alt = path;
  img.title = `${path}\nClick to enlarge`;
  // Toggling a class is enough for a lightbox and needs no window creation,
  // which a locked-down Tauri webview would refuse.
  img.addEventListener("click", () => img.classList.toggle("zoomed"));

  // Saving a copy: a data:-URL download needs a real anchor in the page, so
  // the picture lives in a small figure with its own Save button.
  const figure = document.createElement("figure");
  figure.className = "msg-figure";
  figure.appendChild(img);
  const save = document.createElement("button");
  save.className = "ghost img-save";
  save.textContent = "Save";
  save.title = "Save a copy to your computer";
  save.addEventListener("click", async () => {
    try {
      save.textContent = "Saving…";
      await invoke("image_save", { conn, path, dataUrl });
      save.textContent = "Saved ✓";
      setTimeout(() => (save.textContent = "Save"), 2000);
    } catch (err) {
      save.textContent = "Failed";
      save.title = String(err);
      setTimeout(() => (save.textContent = "Save"), 2000);
    }
  });
  figure.appendChild(save);
  return figure;
}

function addBubble(cls: string, text: string): HTMLElement {
  const div = document.createElement("div");
  div.className = `msg ${cls}`;
  if (cls === "msg-user" || cls === "msg-assistant") {
    renderMessageText(div, text);
  } else {
    div.textContent = text;
  }
  chatLog.appendChild(div);
  chatLog.scrollTop = chatLog.scrollHeight;
  return div;
}

// -- attachments ------------------------------------------------------------

/** Images uploaded for the message being composed, newest last. */
const attachments: string[] = [];
const MAX_ATTACHMENTS = 4;

function renderAttachments() {
  attachStrip.hidden = attachments.length === 0;
  attachStrip.replaceChildren();
  for (const path of attachments) {
    const item = document.createElement("span");
    item.className = "attach-item";
    const url = imageDataUrls.get(path);
    if (url) item.appendChild(picture(url, path));
    else item.textContent = path.split("/").pop() ?? path;
    const remove = document.createElement("button");
    remove.type = "button";
    remove.className = "attach-remove";
    remove.textContent = "×";
    remove.title = `Remove ${path}`;
    remove.addEventListener("click", () => {
      attachments.splice(attachments.indexOf(path), 1);
      renderAttachments();
    });
    item.appendChild(remove);
    attachStrip.appendChild(item);
  }
}

function clearAttachments() {
  attachments.length = 0;
  renderAttachments();
}

/**
 * Uploads picked files and queues their references.
 *
 * The upload happens now rather than at send time so a picture the gateway
 * refuses (wrong type, too big) is reported while the user is still holding
 * the file, not after they have written a message around it.
 */
async function attachFiles(files: FileList | File[]) {
  for (const file of Array.from(files)) {
    if (attachments.length >= MAX_ATTACHMENTS) {
      addBubble("msg-notice", `Only the newest ${MAX_ATTACHMENTS} images are sent to the model.`);
      break;
    }
    try {
      const data = await readAsDataUrl(file);
      const result = await invoke<{ path: string }>("image_upload", {
        conn,
        data,
        name: file.name || null,
      });
      imageDataUrls.set(result.path, data);
      attachments.push(result.path);
    } catch (err) {
      addBubble("msg-error", `${file.name}: ${String(err)}`);
    }
  }
  renderAttachments();
}

function readAsDataUrl(file: File): Promise<string> {
  return new Promise((resolve, reject) => {
    const reader = new FileReader();
    reader.onload = () => resolve(String(reader.result));
    reader.onerror = () => reject(reader.error ?? "could not read the file");
    reader.readAsDataURL(file);
  });
}

chatAttach.addEventListener("click", () => chatFile.click());
chatFile.addEventListener("change", () => {
  if (chatFile.files?.length) void attachFiles(chatFile.files);
  chatFile.value = "";
});

// Dropping a picture onto the chat is the same as attaching it.
chatForm.addEventListener("dragover", (e) => e.preventDefault());
chatForm.addEventListener("drop", (e) => {
  e.preventDefault();
  const files = e.dataTransfer?.files;
  if (files?.length) void attachFiles(Array.from(files).filter((f) => f.type.startsWith("image/")));
});

let streaming = false;
let sending = false;
/** Id of the turn in flight, so the Stop button can cancel exactly that one. */
let activeTurnId: string | null = null;
let refreshingHistory = false;
let historySyncError = "";
let lastHistorySnapshot: string | null = null;

interface DeltaEvent {
  id: string;
  delta: string;
}
interface DoneEvent {
  id: string;
}
interface ErrorEvent {
  id: string;
  message: string;
}
interface UsageEvent {
  id: string;
  /** JSON size in characters of the request body sent for this turn. */
  chars: number;
  /** The engine's real prompt-token count for that request. */
  tokens: number;
}
interface SpeedEvent {
  id: string;
  /** Completion tokens the engine generated for the turn. */
  tokens: number;
  /** Decode time in milliseconds (first token to stream end). */
  ms: number;
}
interface ToolEvent {
  id: string;
  tool: string;
  ok: boolean;
  error?: string;
  /** Stored path of a picture the tool produced, e.g. `images/…png`. */
  image?: string;
}

// Human-readable label for a tool step, so the chat shows what happened rather
// than the raw tool name.
function stepLabel(ev: ToolEvent): string {
  const verb: Record<string, string> = {
    read_file: "read a file",
    write_file: "wrote a file",
    list_dir: "listed a folder",
    web_search: "searched the web",
    remember: "saved a memory",
    recall: "searched memories",
    journal_read: "read the journal",
    grep: "searched files",
    fetch_page: "fetched a web page",
    generate_image: "made an image",
  };
  const did = verb[ev.tool] ?? `used ${ev.tool}`;
  return ev.ok ? did : `${did} failed`;
}

function generatedImagePath(message: ChatMessage): string | null {
  if (message.role !== "tool" || message.name !== "generate_image") return null;
  try {
    const result = JSON.parse(message.content) as { status?: unknown; path?: unknown };
    if (
      result.status === "ok" &&
      typeof result.path === "string" &&
      /^images\/[A-Za-z0-9._+@~-]+$/.test(result.path) &&
      !result.path.includes("..")
    ) {
      return result.path;
    }
  } catch {
    // Not every tool result is JSON; only generated image results are rendered.
  }
  return null;
}

/**
 * The send control doubles as the stop control while a turn is running.
 *
 * It stays a `type="submit"` button rather than being disabled, so the form's
 * submit handler can intercept the second press as a stop instead of the click
 * doing nothing.
 */
function renderSendButton() {
  chatSend.textContent = sending ? "Stop" : "Send";
  chatSend.classList.toggle("stop", sending);
  chatSend.title = sending ? "Stop this reply" : "Send";
}

function stopChat() {
  if (!sending || !activeTurnId) return;
  addBubble("msg-notice", "Stopping…");
  void invoke("chat_cancel", { id: activeTurnId }).catch((err) =>
    addBubble("msg-error", String(err)),
  );
}

async function sendChat(text: string) {
  if (streaming || sending) return;
  const id = crypto.randomUUID();
  streaming = true;
  sending = true;
  activeTurnId = id;
  renderSendButton();

  const pendingMessages: ChatMessage[] = [{ role: "user", content: text }];
  pendingTurns.set(id, pendingMessages);
  history.push(pendingMessages[0]);
  addBubble("msg-user", text);

  const bubble = addBubble("msg-assistant", "");
  let assistantText = "";
  let finished = false;
  startSpeedWatch(id);

  // The model's reasoning stream, shown dimmed above the reply while it
  // arrives. It is stored with the turn and replayed on later requests so the
  // model keeps thinking; it is never rendered as part of the reply.
  let thinkingEl: HTMLElement | null = null;
  let thinkingText = "";
  const noteThinking = (chunk: string) => {
    if (!thinkingEl) {
      thinkingEl = document.createElement("div");
      thinkingEl.className = "msg msg-thinking";
      bubble.before(thinkingEl);
    }
    thinkingText += chunk;
    thinkingEl.textContent = thinkingText;
    chatLog.scrollTop = chatLog.scrollHeight;
  };

  // One-shot listeners for this stream's correlation id.
  const offs = await Promise.all([
    listen<DeltaEvent>("chat://thinking", (e) => {
      if (e.payload.id !== id) return;
      noteThinking(e.payload.delta);
    }),
    listen<DeltaEvent>("chat://delta", (e) => {
      if (e.payload.id !== id) return;
      assistantText += e.payload.delta;
      if (speedWatch && speedWatch.id === id) speedWatch.chars += e.payload.delta.length;
      // Live prose normally has no references; only pay for the structured
      // render once one appears, so token-by-token updates stay cheap.
      if (assistantText.includes("[[images/")) {
        renderMessageText(bubble, assistantText);
      } else {
        bubble.textContent = assistantText;
      }
      // Tool chips may have landed under the reply; keep the prose last.
      if (chatLog.lastElementChild !== bubble) chatLog.appendChild(bubble);
      chatLog.scrollTop = chatLog.scrollHeight;
    }),
    listen<ToolEvent>("chat://tool", (e) => {
      if (e.payload.id !== id) return;
      const chip = addBubble("msg-tool", stepLabel(e.payload));
      if (!e.payload.ok) {
        chip.classList.add("failed");
        chip.title = e.payload.error ?? "the tool reported a failure";
      }
      // A picture the model made is shown immediately, not only after the
      // reply settles, so a long generation does not look like a stall.
      if (e.payload.ok && e.payload.image) {
        const holder = addBubble("msg-assistant", "");
        holder.appendChild(imageElement(e.payload.image));
      }
    }),
    listen<DoneEvent>("chat://done", (e) => {
      if (e.payload.id === id) done();
    }),
    listen<ErrorEvent>("chat://error", (e) => {
      if (e.payload.id !== id) return;
      addBubble("msg-error", e.payload.message);
      done();
    }),
  ]);

  const done = () => {
    if (finished) return;
    finished = true;
    offs.forEach((f) => f());
    if (assistantText) {
      // The reasoning rides in the local history so the very next request
      // replays it, even before the store re-sync lands.
      const assistant: ChatMessage = {
        role: "assistant",
        content: assistantText,
        ...(thinkingText ? { reasoning_content: thinkingText } : {}),
      };
      history.push(assistant);
      pendingMessages.push(assistant);
    }
    else if (bubble.parentElement) bubble.remove();
  };

  try {
    let activePersonality = personality.value;
    try {
      activePersonality = (await syncPersonality()).value;
    } catch (err) {
      const status = document.getElementById("set-personality-status");
      if (status) {
        status.className = "status err";
        status.textContent = `Using the saved local personality; sync failed: ${String(err)}`;
      }
    }
    await invoke("chat_send", {
      conn,
      req: {
        id,
        // The context cap trims what is *sent*; `history` keeps everything so
        // raising the cap later is not a losing change.
        messages: trimHistoryToTokens(history, storedContextSize() || 262144),
        personality: activePersonality,
        thinking: thinking.mode === "" ? null : thinking.mode === "on",
        reasoning_effort: thinking.mode === "off" ? null : thinking.effort || null,
        companion: companionArg(),
      },
    });
    done();
    streaming = false;
    sending = false;
    activeTurnId = null;
    renderSendButton();
    chatInput.focus();
    await refreshChatHistory();
    // The engine's exact figure (if it arrived) is already on the chip; the
    // timer stops here either way.
    stopSpeedWatchTimer();
  } catch (err) {
    addBubble("msg-error", String(err));
    done();
    streaming = false;
    sending = false;
    activeTurnId = null;
    renderSendButton();
    chatInput.focus();
    await refreshChatHistory();
    stopSpeedWatchTimer();
  }
}

function storedMessage(message: StoredTurn["messages"][number]): ChatMessage {
  let toolCalls: unknown;
  if (message.tool_calls) {
    try {
      toolCalls = JSON.parse(message.tool_calls);
    } catch {
      addBubble("msg-notice", "A stored tool call could not be replayed.");
    }
  }
  return {
    role: message.role,
    content: message.content,
    ...(message.name ? { name: message.name } : {}),
    ...(toolCalls !== undefined ? { tool_calls: toolCalls } : {}),
    ...(message.tool_call_id ? { tool_call_id: message.tool_call_id } : {}),
    ...(message.reasoning_content ? { reasoning_content: message.reasoning_content } : {}),
  };
}

function renderStoredTurns(turns: StoredTurn[]) {
  const storedIds = new Set(turns.map((turn) => turn.id));
  for (const id of storedIds) pendingTurns.delete(id);

  const messages = turns.flatMap((turn) => turn.messages.map(storedMessage));
  for (const pending of pendingTurns.values()) messages.push(...pending);

  history.splice(0, history.length, ...messages);
  chatLog.replaceChildren();
  for (const message of messages) {
    if (message.role === "user") {
      addBubble("msg-user", message.content);
    } else if (message.role === "assistant" && message.content.trim()) {
      addBubble("msg-assistant", message.content);
    } else if (message.role === "tool") {
      const ok = !/"ok"\s*:\s*false/i.test(message.content);
      const chip = addBubble(
        "msg-tool",
        stepLabel({ id: "", tool: message.name ?? "tool", ok }),
      );
      if (!ok) {
        chip.classList.add("failed");
        chip.title = message.content;
      }
      const image = generatedImagePath(message);
      if (ok && image) {
        const holder = addBubble("msg-assistant", "");
        holder.appendChild(imageElement(image));
      }
    }
  }
  chatLog.scrollTop = chatLog.scrollHeight;
}

async function refreshChatHistory() {
  if (streaming || sending || refreshingHistory || !conn.base) return;
  refreshingHistory = true;
  try {
    const response = (await invoke("chat_history", {
      conn,
      companion: companionArg(),
    })) as { turns: StoredTurn[] };
    const turns = response.turns ?? [];
    const snapshot = JSON.stringify(turns);
    if (snapshot !== lastHistorySnapshot) {
      renderStoredTurns(turns);
      lastHistorySnapshot = snapshot;
    }
    historySyncError = "";
  } catch (err) {
    const message = String(err);
    if (message !== historySyncError) {
      addBubble("msg-notice", `Chat history sync failed: ${message}`);
      historySyncError = message;
    }
  } finally {
    refreshingHistory = false;
  }
}

chatForm.addEventListener("submit", (e) => {
  e.preventDefault();
  // While a turn runs the button reads "Stop", so the same press cancels it
  // rather than queueing a second prompt.
  if (streaming || sending) {
    stopChat();
    return;
  }
  const text = chatInput.value.trim();
  if (!text && attachments.length === 0) return;
  chatInput.value = "";
  // References join the text rather than travelling beside it: the transcript,
  // the sync protocol and the journal are plain text, so this is the one shape
  // that survives all of them.
  const message = [text, ...attachments.map((p) => `[[${p}]]`)]
    .filter(Boolean)
    .join("\n");
  clearAttachments();
  sendChat(message);
});

void initCompanions();
setInterval(refreshChatHistory, 3000);

// Non-fatal warnings from the shell (e.g. a reply that streamed fine but could
// not be recorded for the journal). Registered once, outside any single
// stream's listeners, because the shell emits these after `chat://done`.
void listen<{ id: string; message: string }>("chat://notice", (e) => {
  addBubble("msg-notice", e.payload.message);
});

// Token-calibration samples from the shell (request body size vs the engine's
// real prompt-token count). Drives the chars-per-token used when trimming the
// sent window; silent when the engine cannot report a count.
void listen<UsageEvent>("chat://usage", (e) => {
  recordTokenSample(e.payload.chars, e.payload.tokens);
});

chatInput.addEventListener("keydown", (e) => {
  if (e.key === "Enter" && !e.shiftKey) {
    e.preventDefault();
    chatForm.requestSubmit();
  }
});

// ---------------------------------------------------------------------------
// Journal browser
// ---------------------------------------------------------------------------

interface JournalFile {
  name: string;
  kind: string;
  size_bytes: number;
  modified_ms: number;
}

const journalList = document.getElementById("journal-list") as HTMLUListElement;
const readerTitle = document.getElementById("journal-reader-title")!;
const readerBody = document.getElementById("journal-reader-body")!;

/** Name of the entry currently shown in the reader, so a delete can clear it. */
let currentJournal: string | null = null;

document.getElementById("journal-refresh")!.addEventListener("click", refreshJournal);

/**
 * Categories of the journal list, in display order. Names come from the
 * gateway's filename classification: `sync-*` digests (conversation the phone
 * had while offline) vs `YYYY-MM-DD` daily digests, with anything hand-written
 * landing in "other".
 */
const JOURNAL_CATEGORIES: { kind: string; title: string }[] = [
  { kind: "daily", title: "Daily summaries" },
  { kind: "sync", title: "Phone (edge sessions)" },
  { kind: "other", title: "Other" },
];

function journalEntryLi(f: JournalFile): HTMLLIElement {
  const li = document.createElement("li");
  const name = document.createElement("div");
  name.className = "j-name";
  const kind = document.createElement("span");
  kind.className = "journal-kind";
  kind.textContent = f.kind === "daily" ? "\u{1F4C5}" : "\u{1F4F1}";
  name.appendChild(kind);
  name.appendChild(document.createTextNode(f.name));
  const meta = document.createElement("div");
  meta.className = "j-meta";
  const when = new Date(f.modified_ms).toLocaleString();
  meta.textContent = `${f.kind} · ${f.size_bytes.toLocaleString()} B · ${when}`;
  li.appendChild(name);
  li.appendChild(meta);
  li.addEventListener("click", () => {
    journalList
      .querySelectorAll("li.selected")
      .forEach((x) => x.classList.remove("selected"));
    li.classList.add("selected");
    openJournal(f.name);
  });
  const del = document.createElement("button");
  del.className = "ghost j-delete";
  del.textContent = "Delete";
  del.title = "Delete this journal entry permanently";
  del.addEventListener("click", async (ev) => {
    ev.stopPropagation();
    if (!confirm(`Delete ${f.name}? This cannot be undone.`)) return;
    try {
      await invoke("journal_delete", { conn, name: f.name });
      li.remove();
      if (currentJournal === f.name) {
        currentJournal = null;
        readerTitle.textContent = "Select an entry";
        readerBody.textContent = "";
      }
    } catch (err) {
      alert(`Deleting ${f.name} failed: ${String(err)}`);
    }
  });
  li.appendChild(del);
  return li;
}

async function refreshJournal() {
  journalList.replaceChildren();
  try {
    const res = (await invoke("journal_list", { conn })) as {
      files: JournalFile[];
    };
    if (!res.files.length) {
      const li = document.createElement("li");
      li.textContent = "No journal entries yet.";
      journalList.appendChild(li);
      return;
    }
    JOURNAL_CATEGORIES.forEach((cat) => {
      const files = res.files.filter((f) => f.kind === cat.kind);
      if (!files.length) return;
      const header = document.createElement("li");
      header.className = "journal-category";
      header.textContent = `${cat.title} (${files.length})`;
      journalList.appendChild(header);
      files.forEach((f) => journalList.appendChild(journalEntryLi(f)));
    });
    // Anything unexpectedly new still gets shown, under its own kind.
    const categorised = new Set(JOURNAL_CATEGORIES.map((c) => c.kind));
    res.files
      .filter((f) => !categorised.has(f.kind))
      .forEach((f) => journalList.appendChild(journalEntryLi(f)));
  } catch (err) {
    const li = document.createElement("li");
    li.textContent = String(err);
    journalList.appendChild(li);
  }
}

async function openJournal(name: string) {
  currentJournal = name;
  readerTitle.textContent = name;
  readerBody.textContent = "…";
  try {
    const res = (await invoke("journal_read", { conn, name })) as {
      content?: string;
      error?: { message: string };
    };
    readerBody.textContent = res.content ?? res.error?.message ?? "(empty)";
  } catch (err) {
    readerBody.textContent = String(err);
  }
}

// ---------------------------------------------------------------------------
// Settings
// ---------------------------------------------------------------------------

const setBase = document.getElementById("set-base") as HTMLInputElement;
const setToken = document.getElementById("set-token") as HTMLInputElement;
const setStatus = document.getElementById("set-status")!;
const setPersonality = document.getElementById("set-personality") as HTMLTextAreaElement;
const setPersonalityStatus = document.getElementById("set-personality-status")!;

setBase.value = conn.base;
setToken.value = conn.token;
setPersonality.value = personality.value;

async function refreshPersonalityFromGateway() {
  setPersonalityStatus.className = "status";
  setPersonalityStatus.textContent = "Syncing…";
  try {
    const setting = await syncPersonality();
    setPersonalityStatus.className = "status ok";
    setPersonalityStatus.textContent = setting.updated_at
      ? "Personality synced."
      : "No shared personality is set.";
  } catch (err) {
    setPersonalityStatus.className = "status err";
    setPersonalityStatus.textContent = `Using the saved local personality; sync failed: ${String(err)}`;
  }
}

document.getElementById("set-personality-save")!.addEventListener("click", async () => {
  const value = setPersonality.value.trim();
  if (Array.from(value).length > 2000 || new TextEncoder().encode(value).length > 8 * 1024) {
    setPersonalityStatus.className = "status err";
    setPersonalityStatus.textContent = "Personality must be 2000 characters or fewer.";
    return;
  }
  const updated_at = Math.max(Date.now(), personality.updated_at + 1);
  savePersonalityLocally({ value, updated_at });
  setPersonalityStatus.className = "status";
  setPersonalityStatus.textContent = "Saved locally; syncing…";
  try {
    const setting = await syncPersonality();
    setPersonalityStatus.className = "status ok";
    setPersonalityStatus.textContent = setting.updated_at === updated_at && setting.value === value
      ? "Personality saved and synced."
      : "A newer personality setting was already synced; using that setting.";
  } catch (err) {
    setPersonalityStatus.className = "status err";
    setPersonalityStatus.textContent = `Saved locally; sync pending: ${String(err)}`;
  }
});

// -- memory editor ------------------------------------------------------------

const setMemory = document.getElementById("set-memory") as HTMLTextAreaElement;
const setMemoryStatus = document.getElementById("set-memory-status")!;
const setMemoryTokens = document.getElementById("set-memory-tokens")!;

async function refreshMemory() {
  setMemoryStatus.className = "status";
  setMemoryStatus.textContent = "Loading memory…";
  try {
    const res = (await invoke("memory_get", {
      conn,
      companion: companionArg(),
    })) as {
      content?: string;
      tokens?: number;
    };
    setMemory.value = res.content ?? "";
    setMemoryTokens.textContent = typeof res.tokens === "number" ? `~${res.tokens} tokens` : "";
    setMemoryStatus.className = "status ok";
    setMemoryStatus.textContent = "Memory loaded.";
  } catch (err) {
    setMemoryStatus.className = "status err";
    setMemoryStatus.textContent = String(err);
  }
}

document.getElementById("set-memory-reload")!.addEventListener("click", refreshMemory);

document.getElementById("set-memory-save")!.addEventListener("click", async () => {
  setMemoryStatus.className = "status";
  setMemoryStatus.textContent = "Saving…";
  try {
    const res = (await invoke("memory_set", {
      conn,
      content: setMemory.value,
      companion: companionArg(),
    })) as {
      tokens?: number;
      backup?: string;
    };
    setMemoryTokens.textContent = typeof res.tokens === "number" ? `~${res.tokens} tokens` : "";
    setMemoryStatus.className = "status ok";
    // A backup only exists once there was a previous version to keep.
    const backedUp = res.backup && !res.backup.endsWith("MEMORY.md");
    setMemoryStatus.textContent = backedUp
      ? `Memory saved. Previous version kept as ${res.backup}.`
      : "Memory saved.";
  } catch (err) {
    setMemoryStatus.className = "status err";
    setMemoryStatus.textContent = String(err);
  }
});

// -- desktop context size -----------------------------------------------------

const setContextSize = document.getElementById("set-context-size") as HTMLInputElement;
const setContextSizeLabel = document.getElementById("set-context-size-label")!;
const setContextSizeStatus = document.getElementById("set-context-size-status")!;

function contextLabel(tokens: number): string {
  return tokens >= 1024 ? `${Math.round(tokens / 1024)}k tokens` : String(tokens);
}

const CONTEXT_SIZE_KEY = "etern.contextSize";

/**
 * Shared high-power settings: the context cap and the reasoning knobs.
 *
 * These live on the gateway (`/etern/settings`) so both apps follow one
 * copy. localStorage is a mirror only — it keeps the UI populated (and the
 * send path working) while the gateway is unreachable, and a value saved
 * there is pushed on the next save.
 */
interface SharedModelSettings {
  context_cap: number;
  thinking: "" | "on" | "off";
  effort: string;
}

let shared = loadSharedLocal();

function loadSharedLocal(): SharedModelSettings {
  try {
    const raw = localStorage.getItem(CONTEXT_SIZE_KEY);
    const cap = Number(raw);
    const thinkingRaw = localStorage.getItem(THINKING_KEY);
    const thinking = thinkingRaw
      ? (JSON.parse(thinkingRaw) as Partial<ThinkingSetting>)
      : null;
    return {
      context_cap:
        Number.isFinite(cap) && cap >= 0 && cap <= 262144
          ? Math.round(cap)
          : 0,
      thinking: thinking && ["", "on", "off"].includes(String(thinking.mode))
        ? (thinking.mode as SharedModelSettings["thinking"])
        : "",
      effort: thinking?.effort ?? "",
    };
  } catch {
    return { context_cap: 0, thinking: "", effort: "" };
  }
}

function cacheShared(next: SharedModelSettings) {
  shared = next;
  localStorage.setItem(CONTEXT_SIZE_KEY, String(next.context_cap));
}

/** Pulls the shared settings from the gateway and repaints both controls. */
async function refreshSharedSettings() {
  try {
    const remote = (await invoke("settings_get", {
      conn,
    })) as Partial<SharedModelSettings>;
    cacheShared({
      context_cap:
        Number.isFinite(remote.context_cap ?? NaN) &&
        (remote.context_cap ?? 0) >= 0 &&
        (remote.context_cap ?? 0) <= 262144
          ? Math.round(remote.context_cap ?? 0)
          : 0,
      thinking: ["", "on", "off"].includes(String(remote.thinking))
        ? (remote.thinking as SharedModelSettings["thinking"])
        : "",
      effort: String(remote.effort ?? ""),
    });
    applySharedToUi();
  } catch {
    // The gateway is not reachable; the cached copy stays in effect and the
    // next save retries the push.
  }
}

/** Best-effort push of the current shared copy; failures are silent. */
async function pushSharedSettings() {
  try {
    await invoke("settings_set", {
      conn,
      contextCap: shared.context_cap,
      thinking: shared.thinking,
      effort: shared.effort,
    });
  } catch {
    // Offline: the local mirror already holds the change and the next
    // successful refresh after the gateway returns will confirm it.
  }
}

function storedContextSize(): number {
  return shared.context_cap;
}

/**
 * Drops the oldest exchanges until the pending window fits the context cap
 * with 20% of the cap held back as headroom (`TRIM_HEADROOM`) for the
 * injected system, personality, and tool blocks and the next exchange.
 *
 * Token counts are estimated at `charsPerToken()` chars per token. The ratio
 * starts at `DEFAULT_CHARS_PER_TOKEN` — deliberately below the common ~4
 * (this model's tokenizer runs closer to ~3.1 for English) — and is then
 * auto-calibrated: after every turn the shell pairs the request body's
 * character count with the engine's own prompt-token count and nudges the
 * ratio toward the observed value (`recordTokenSample`), clamped to a sane
 * range so one odd request cannot wreck the estimate. The visible transcript
 * keeps everything; only the sent window is trimmed. Always keeps the
 * newest user message.
 *
 * Without the headroom, trimming to the cap alone leaves the window sitting
 * right at the limit: injected blocks plus one exchange push it back over,
 * and the engine reloads its whole prefix on every single message. The
 * headroom buys several messages between reloads.
 */
const TRIM_HEADROOM = 0.2;
const DEFAULT_CHARS_PER_TOKEN = 3;
const MIN_CHARS_PER_TOKEN = 2;
const MAX_CHARS_PER_TOKEN = 5;
const CALIBRATION_ALPHA = 0.25;
const CALIBRATION_STORAGE_KEY = "eternai.charsPerToken";

/** Observed chars-per-token, folded in from calibration samples. Null = uncalibrated. */
let calibratedCharsPerToken: number | null = null;

/**
 * Effective chars-per-token for the estimate. A calibrated ratio is trusted
 * as-is — it is measured against the engine's real tokenizer — while the
 * fallback stays deliberately pessimistic so an uncalibrated first turn still
 * fits the cap.
 */
function charsPerToken(): number {
  if (calibratedCharsPerToken !== null) return calibratedCharsPerToken;
  return DEFAULT_CHARS_PER_TOKEN;
}

/** Restores a previously calibrated ratio from disk. */
function loadCharsPerToken(): void {
  try {
    const raw = localStorage.getItem(CALIBRATION_STORAGE_KEY);
    const value = raw ? Number(raw) : NaN;
    if (Number.isFinite(value) && value >= MIN_CHARS_PER_TOKEN && value <= MAX_CHARS_PER_TOKEN) {
      calibratedCharsPerToken = value;
    }
  } catch {
    // Storage unavailable in some webviews; the default holds.
  }
}

/**
 * One calibration sample: `chars` is the JSON size of the request body the
 * shell sent, `tokens` the engine's real prompt-token count for it. The
 * observed ratio is folded into the running estimate with an EMA so no single
 * request (a big JSON escaping turn, a template hiccup) swings the window.
 */
function recordTokenSample(chars: number, tokens: number): void {
  if (!Number.isFinite(chars) || !Number.isFinite(tokens) || chars <= 0 || tokens <= 0) return;
  const observed = Math.min(
    MAX_CHARS_PER_TOKEN,
    Math.max(MIN_CHARS_PER_TOKEN, chars / tokens),
  );
  const previous = calibratedCharsPerToken ?? DEFAULT_CHARS_PER_TOKEN;
  calibratedCharsPerToken = previous * (1 - CALIBRATION_ALPHA) + observed * CALIBRATION_ALPHA;
  try {
    localStorage.setItem(CALIBRATION_STORAGE_KEY, String(calibratedCharsPerToken));
  } catch {
    // Persisted calibration is a nicety; the estimate already works.
  }
}

loadCharsPerToken();

function trimHistoryToTokens(
  messages: ChatMessage[],
  capTokens: number,
): ChatMessage[] {
  const budget = capTokens * charsPerToken() * (1 - TRIM_HEADROOM);
  let chars = 0;
  for (let i = messages.length - 1; i >= 0; i--) {
    chars += messages[i].content.length;
    if (chars > budget) return messages.slice(i + 1);
  }
  return [...messages];
}

function applySharedToUi() {
  setContextSize.value = String(shared.context_cap || 262144);
  setContextSizeLabel.textContent = contextLabel(Number(setContextSize.value));
  if (setThinking && setThinkingEffort) {
    // The send path reads the global `thinking`, so the shared copy has to
    // flow into it as well, not just the controls.
    thinking = {
      mode: shared.thinking,
      effort: shared.effort as ThinkingSetting["effort"],
    };
    saveThinking();
    setThinking.value = thinking.mode;
    setThinkingEffort.value = thinking.effort;
    setThinkingEffort.disabled = thinking.mode === "off";
  }
}

setContextSize.value = String(shared.context_cap || 262144);
setContextSizeLabel.textContent = contextLabel(Number(setContextSize.value));
setContextSize.addEventListener("input", () => {
  setContextSizeLabel.textContent = contextLabel(Number(setContextSize.value));
});

document.getElementById("set-context-size-save")!.addEventListener("click", () => {
  cacheShared({
    ...shared,
    context_cap: Number(setContextSize.value),
  });
  // The local mirror is the source for sends even offline; the gateway copy
  // catches up here, or on the next refresh once it is reachable.
  void pushSharedSettings();
  setContextSizeStatus.className = "status ok";
  setContextSizeStatus.textContent = `Context capped at ${contextLabel(Number(setContextSize.value))} for new prompts.`;
});

const setThinking = document.getElementById("set-thinking") as HTMLSelectElement | null;
const setThinkingEffort = document.getElementById("set-thinking-effort") as HTMLSelectElement | null;

if (setThinking && setThinkingEffort) {
  setThinking.value = thinking.mode;
  setThinkingEffort.value = thinking.effort;
  const effortEnabled = () => {
    // Effort is meaningless once the template is told not to think.
    setThinkingEffort.disabled = thinking.mode === "off";
  };
  effortEnabled();
  setThinking.addEventListener("change", () => {
    thinking = { ...thinking, mode: setThinking.value as ThinkingSetting["mode"] };
    saveThinking();
    shared = { ...shared, thinking: thinking.mode };
    void pushSharedSettings();
    effortEnabled();
  });
  setThinkingEffort.addEventListener("change", () => {
    thinking = { ...thinking, effort: setThinkingEffort.value as ThinkingSetting["effort"] };
    saveThinking();
    shared = { ...shared, effort: thinking.effort };
    void pushSharedSettings();
  });
  void refreshSharedSettings();
}

// -- embedded host status ----------------------------------------------------

interface HostStatus {
  running: boolean;
  error?: string | null;
  base: string;
  tls_port?: number | null;
  cert_pin?: string | null;
  data_dir: string;
}

const hostStatusEl = document.getElementById("host-status")!;

async function refreshHostStatus() {
  try {
    const s = (await invoke("gateway_status")) as HostStatus;
    if (s.running) {
      hostStatusEl.className = "status ok";
      const tls = s.tls_port ? ` · TLS :${s.tls_port} (phones pair here)` : "";
      hostStatusEl.textContent = `Embedded gateway running at ${s.base}${tls} · data in ${s.data_dir}`;
    } else {
      hostStatusEl.className = "status err";
      hostStatusEl.textContent = s.error ?? "The embedded gateway is not running.";
    }
  } catch (err) {
    hostStatusEl.className = "status err";
    hostStatusEl.textContent = String(err);
  }
}

document.getElementById("host-use-embedded")!.addEventListener("click", async () => {
  const s = (await invoke("gateway_status")) as HostStatus;
  conn = { base: s.base, token: conn.token };
  setBase.value = conn.base;
  saveConn();
  setStatus.className = "status ok";
  setStatus.textContent = "Using the embedded gateway.";
  pollStatus();
  void refreshChatHistory();
});

document.getElementById("set-save")!.addEventListener("click", () => {
  conn = { base: setBase.value.trim().replace(/\/+$/, ""), token: setToken.value.trim() };
  saveConn();
  setStatus.className = "status ok";
  setStatus.textContent = "Saved.";
  pollStatus();
  void refreshChatHistory();
  void refreshPersonalityFromGateway();
});

document.getElementById("set-test")!.addEventListener("click", async () => {
  setStatus.className = "status";
  setStatus.textContent = "Testing…";
  const probe: Conn = {
    base: setBase.value.trim().replace(/\/+$/, ""),
    token: setToken.value.trim(),
  };
  try {
    const h = (await invoke("gateway_health", { conn: probe })) as {
      engine_ready_s?: boolean;
      model?: string | null;
    };
    setStatus.className = "status ok";
    setStatus.textContent = h.engine_ready_s
      ? `Gateway reachable, engine ready (${h.model ?? "no model"}).`
      : "Gateway reachable, but the engine is not ready yet.";
  } catch (err) {
    setStatus.className = "status err";
    setStatus.textContent = String(err);
  }
});

// ---------------------------------------------------------------------------
// Pairing (M6)
// ---------------------------------------------------------------------------

const pairStatus = document.getElementById("pair-status")!;
const pairQr = document.getElementById("pair-qr")!;
const pairPayload = document.getElementById("pair-payload")!;
const devicesTable = document.getElementById("devices-table") as HTMLTableElement;
const devicesBody = document.getElementById("devices-body")!;
const pairNetwork = document.getElementById("pair-network") as HTMLSelectElement;
const PAIR_NETWORK_KEY = "eternai.pair-network";

pairNetwork.value = localStorage.getItem(PAIR_NETWORK_KEY) === "tailscale" ? "tailscale" : "lan";
pairNetwork.addEventListener("change", () => {
  localStorage.setItem(PAIR_NETWORK_KEY, pairNetwork.value);
});

interface HealthInfo {
  lan_ip?: string | null;
  tailscale_ip?: string | null;
  tls_port?: number | null;
  cert_pin?: string | null;
}

interface DeviceRow {
  id: string;
  name: string;
  created_ts: number;
  revoked: boolean;
  token_prefix: string;
}

function setPairStatus(cls: string, text: string) {
  pairStatus.className = `status ${cls}`;
  pairStatus.textContent = text;
}

async function generatePairCode() {
  pairQr.hidden = true;
  pairPayload.hidden = true;
  setPairStatus("", "Generating…");
  let health: HealthInfo;
  try {
    health = (await invoke("gateway_health", { conn })) as HealthInfo;
  } catch (err) {
    setPairStatus("err", String(err));
    return;
  }
  const { tls_port: port, cert_pin: pin } = health;
  if (!port || !pin) {
    setPairStatus(
      "err",
      "This gateway has no TLS listener, so there is nothing secure to pair against.\n" +
        "Start the gateway with --tls-listen (see Settings notes) and reload.",
    );
    return;
  }
  const useTailscale = pairNetwork.value === "tailscale";
  const host = useTailscale ? health.tailscale_ip : health.lan_ip;
  if (!host) {
    setPairStatus(
      "err",
      useTailscale
        ? "No Tailscale IPv4 address was detected. Make sure Tailscale is installed and connected on the desktop, then restart the gateway."
        : "No local network address was detected for this gateway.",
    );
    return;
  }
  let pairing: { code: string; expires_ts: number };
  try {
    pairing = (await invoke("pair_create", { conn })) as {
      code: string;
      expires_ts: number;
    };
  } catch (err) {
    setPairStatus("err", String(err));
    return;
  }
  const payload = JSON.stringify({ host, port, cert_pin: pin, code: pairing.code });
  try {
    const qr = (await invoke("pair_qr", { payload })) as { svg: string };
    pairQr.replaceChildren();
    pairQr.insertAdjacentHTML("beforeend", qr.svg);
    pairPayload.textContent = payload;
    pairQr.hidden = false;
    pairPayload.hidden = false;
    const expires = new Date(pairing.expires_ts * 1000).toLocaleTimeString();
    const network = useTailscale ? "Tailscale" : "local Wi-Fi";
    setPairStatus("ok", `Code ${pairing.code} valid until ${expires}. Scan it over ${network}.`);
  } catch (err) {
    setPairStatus("err", String(err));
  }
}

async function refreshDevices() {
  if (!conn.base || !conn.token) return;
  try {
    const res = (await invoke("devices_list", { conn })) as { devices: DeviceRow[] };
    devicesBody.replaceChildren();
    if (!res.devices.length) {
      devicesTable.hidden = true;
      return;
    }
    res.devices.forEach((d) => {
      const tr = document.createElement("tr");
      const name = document.createElement("td");
      name.textContent = d.name;
      if (d.revoked) name.className = "revoked";
      const token = document.createElement("td");
      token.textContent = `${d.token_prefix}…`;
      const when = document.createElement("td");
      when.textContent = new Date(d.created_ts * 1000).toLocaleDateString();
      const action = document.createElement("td");
      if (!d.revoked) {
        const btn = document.createElement("button");
        btn.className = "ghost";
        btn.textContent = "Revoke";
        btn.addEventListener("click", async () => {
          try {
            await invoke("device_revoke", { conn, id: d.id });
            refreshDevices();
          } catch (err) {
            setPairStatus("err", String(err));
          }
        });
        action.appendChild(btn);
      }
      tr.append(name, token, when, action);
      devicesBody.appendChild(tr);
    });
    devicesTable.hidden = false;
  } catch {
    devicesTable.hidden = true;
  }
}

document.getElementById("pair-generate")!.addEventListener("click", generatePairCode);
document.getElementById("devices-refresh")!.addEventListener("click", refreshDevices);

// ---------------------------------------------------------------------------
// Danger zone
// ---------------------------------------------------------------------------

const clearStatus = document.getElementById("history-clear-status")!;

function setClearStatus(cls: string, text: string) {
  clearStatus.className = `status ${cls}`;
  clearStatus.textContent = text;
}

document.getElementById("history-clear")!.addEventListener("click", async () => {
  if (!conn.base) {
    setClearStatus("err", "Save a gateway connection first.");
    return;
  }
  if (!confirm("Delete every stored conversation turn? Journal entries are kept. This cannot be undone.")) {
    return;
  }
  setClearStatus("", "Clearing…");
  try {
    const res = (await invoke("history_clear", { conn })) as {
      cleared?: number;
      error?: { message: string };
    };
    if (res.cleared === undefined) {
      setClearStatus("err", res.error?.message ?? "the gateway did not clear anything");
      return;
    }
    // The in-memory transcript is a copy of what the gateway held; drop it too
    // or the next prompt would resend the turns we just deleted.
    history.length = 0;
    chatLog.replaceChildren();
    setClearStatus("ok", `Deleted ${res.cleared} turn(s). Reconnect the phone so it pulls the empty window.`);
  } catch (err) {
    setClearStatus("err", String(err));
  }
});

// ---------------------------------------------------------------------------
// Companions: selector, switching, and management
// ---------------------------------------------------------------------------

const companionSelect = document.getElementById(
  "companion-select",
) as HTMLSelectElement;
const companionAdminList = document.getElementById(
  "companion-admin-list",
) as HTMLUListElement;
const companionStatus = document.getElementById("companion-status")!;
const companionNewId = document.getElementById(
  "companion-new-id",
) as HTMLInputElement;
const companionNewName = document.getElementById(
  "companion-new-name",
) as HTMLInputElement;

function setCompanionStatus(kind: "ok" | "err" | "", text: string) {
  companionStatus.className = kind ? `status ${kind}` : "status";
  companionStatus.textContent = text;
}

async function loadCompanions(): Promise<CompanionRow[]> {
  try {
    const res = (await invoke("companions_list", { conn })) as CompanionRow[];
    companions = Array.isArray(res) ? res : [];
  } catch {
    // A gateway that has not been contacted yet (or a transient failure) must
    // not wipe a list we already have; the default companion works unlisted.
    if (companions.length === 0) companions = [];
  }
  if (!companions.some((c) => c.id === activeCompanionId)) {
    activeCompanionId = DEFAULT_COMPANION_ID;
    localStorage.setItem(COMPANION_KEY, activeCompanionId);
  }
  renderCompanionSelect();
  renderCompanionAdmin();
  return companions;
}

function renderCompanionSelect() {
  companionSelect.replaceChildren();
  for (const c of companions) {
    const opt = document.createElement("option");
    opt.value = c.id;
    opt.textContent = c.name;
    companionSelect.appendChild(opt);
  }
  companionSelect.value = activeCompanionId;
}

function renderCompanionAdmin() {
  companionAdminList.replaceChildren();
  for (const c of companions) {
    const row = document.createElement("li");

    const label = document.createElement("span");
    label.textContent =
      c.id === DEFAULT_COMPANION_ID ? `${c.name} (default)` : c.name;
    row.appendChild(label);

    const actions = document.createElement("span");
    actions.className = "row";

    const rename = document.createElement("button");
    rename.textContent = "Rename";
    rename.className = "ghost";
    rename.addEventListener("click", () => startRename(c, row, label));

    actions.appendChild(rename);

    if (c.id !== DEFAULT_COMPANION_ID) {
      const duplicate = document.createElement("button");
      duplicate.textContent = "Duplicate";
      duplicate.className = "ghost";
      duplicate.addEventListener("click", () => startDuplicate(c));
      actions.appendChild(duplicate);

      const del = document.createElement("button");
      del.textContent = "Delete";
      del.className = "ghost";
      del.addEventListener("click", () => deleteCompanion(c));
      actions.appendChild(del);
    }

    row.appendChild(actions);
    companionAdminList.appendChild(row);
  }
}

function startRename(
  c: CompanionRow,
  row: HTMLLIElement,
  label: HTMLSpanElement,
) {
  const input = document.createElement("input");
  input.type = "text";
  input.value = c.name;
  const save = document.createElement("button");
  save.textContent = "Save";
  row.replaceChildren(label, input, save);
  const commit = async () => {
    const name = input.value.trim();
    if (!name || name === c.name) {
      renderCompanionAdmin();
      return;
    }
    try {
      await invoke("companions_rename", { conn, id: c.id, name });
      setCompanionStatus("ok", `Renamed to ${name}.`);
      await loadCompanions();
    } catch (err) {
      setCompanionStatus("err", String(err));
      renderCompanionAdmin();
    }
  };
  save.addEventListener("click", commit);
  input.addEventListener("keydown", (e) => {
    if (e.key === "Enter") commit();
  });
  input.focus();
}

function startDuplicate(c: CompanionRow) {
  const existing = companionAdminList.querySelector(
    ".companion-duplicate-form",
  );
  if (existing) existing.remove();

  const row = document.createElement("li");
  row.className = "row companion-duplicate-form";

  const newId = document.createElement("input");
  newId.type = "text";
  newId.placeholder = "new id (a-z, 0-9, -)";
  newId.spellcheck = false;

  const newName = document.createElement("input");
  newName.type = "text";
  newName.placeholder = `Copy of ${c.name}`;

  const copyChat = document.createElement("label");
  const copyChatBox = document.createElement("input");
  copyChatBox.type = "checkbox";
  copyChatBox.checked = true;
  copyChat.appendChild(copyChatBox);
  copyChat.append(" chat");

  const copyMemory = document.createElement("label");
  const copyMemoryBox = document.createElement("input");
  copyMemoryBox.type = "checkbox";
  copyMemoryBox.checked = true;
  copyMemory.appendChild(copyMemoryBox);
  copyMemory.append(" memory");

  const go = document.createElement("button");
  go.textContent = "Duplicate";
  go.addEventListener("click", async () => {
    const id = newId.value.trim();
    const name = newName.value.trim() || `Copy of ${c.name}`;
    if (!/^[a-z0-9-]{1,64}$/.test(id)) {
      setCompanionStatus("err", "New id must be lowercase letters, digits, or dashes.");
      return;
    }
    try {
      await invoke("companions_duplicate", {
        conn,
        id: c.id,
        newId: id,
        newName: name,
        copyMemory: copyMemoryBox.checked,
        copyChat: copyChatBox.checked,
      });
      setCompanionStatus("ok", `Duplicated ${c.name} as ${name}.`);
      companionNewId.value = "";
      companionNewName.value = "";
      await loadCompanions();
    } catch (err) {
      setCompanionStatus("err", String(err));
    }
  });

  row.append(newId, newName, copyChat, copyMemory, go);
  companionAdminList.appendChild(row);
  newId.focus();
}

let deleteArmId = "";

async function deleteCompanion(c: CompanionRow) {
  // No native dialogs in the webview, so the first press only arms the delete
  // and the second one performs it.
  if (!c.id || c.id === DEFAULT_COMPANION_ID) return;
  if (deleteArmId !== c.id) {
    deleteArmId = c.id;
    setCompanionStatus("", `Press Delete again to remove ${c.name} and its history.`);
    return;
  }
  deleteArmId = "";
  try {
    const res = (await invoke("companions_delete", { conn, id: c.id })) as {
      turns_deleted?: number;
    };
    // The per-companion personality cache outlives the id: without this, a
    // companion recreated under the same id would resurrect the deleted one's
    // personality (and sync it back to the gateway).
    localStorage.removeItem(personalityStorageKey(c.id));
    setCompanionStatus("ok", `Deleted ${c.name} (${res.turns_deleted ?? 0} turns).`);
    if (activeCompanionId === c.id) {
      await switchToCompanion(DEFAULT_COMPANION_ID);
    }
    await loadCompanions();
  } catch (err) {
    setCompanionStatus("err", String(err));
  }
}
/** Reloads every companion-scoped surface after the active companion changed. */
async function applyCompanionSwitch(id: string) {
  companionSelect.value = id;
  personality = loadPersonality();
  setPersonality.value = personality.value;
  // Reset the chat view; refreshChatHistory repaints it from this companion's
  // stored turns. Clearing the snapshot forces the repaint even when both
  // companions happen to hold the same (empty) transcript.
  history.length = 0;
  // Pending turns are per companion too: leftover in-flight turns from the
  // previous one would be re-appended to this companion's fresh transcript.
  pendingTurns.clear();
  chatLog.replaceChildren();
  lastHistorySnapshot = null;
  historySyncError = "";
  // Skipped while a turn is in flight, which is fine: send() re-calls
  // refreshChatHistory when the turn ends and the cleared snapshot by then
  // forces the repaint.
  void refreshChatHistory();
  void refreshMemory();
  void refreshPersonalityFromGateway();
}

async function switchToCompanion(id: string) {
  // Land on the id before switching views: every scoped invoke and turn
  // record reads companionArg(), so a later assignment would repaint the
  // previous companion's history and misroute new turns.
  if (activeCompanionId !== id) {
    activeCompanionId = id;
    localStorage.setItem(COMPANION_KEY, activeCompanionId);
  }
  await applyCompanionSwitch(id);
}

companionSelect.addEventListener("change", async () => {
  await switchToCompanion(companionSelect.value);
});

document.getElementById("companion-create")!.addEventListener("click", async () => {
  const id = companionNewId.value.trim();
  const name = companionNewName.value.trim() || id;
  if (!/^[a-z0-9-]{1,64}$/.test(id)) {
    setCompanionStatus("err", "Id must be lowercase letters, digits, or dashes.");
    return;
  }
  try {
    await invoke("companions_create", { conn, id, name });
    setCompanionStatus("ok", `Created ${name}.`);
    companionNewId.value = "";
    companionNewName.value = "";
    await loadCompanions();
    await switchToCompanion(id);
  } catch (err) {
    setCompanionStatus("err", String(err));
  }
});

/** Boot: load the list, then pull this companion's history, personality, and
 * memory. The gateway may be slow to answer at process start, so a failure
 * here is silent — the 3-second poll and the Settings tab retry. */
async function initCompanions() {
  await loadCompanions();
  void refreshChatHistory();
  void refreshPersonalityFromGateway();
  void refreshMemory();
}
