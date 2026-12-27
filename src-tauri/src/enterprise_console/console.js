// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

// The policy console's page. Everything shown is set as text, never as markup:
// the logs hold what a sandboxed program sent.
"use strict";

const $ = (id) => document.getElementById(id);
const FEATURES = "features.disabled";
const TOKEN = "waylode-console-token";
const MAX_FILE_BYTES = 1024 * 1024;

let state = null;
/** The policy being edited. Keys this page has no control for are kept. */
let policy = {};
/** Whether the person changed it since it was opened, cleared or downloaded. */
let edited = false;
let audit = null;
/** The edited policy as Waylode reads it, once checked; null while it would be rejected. */
let checked = null;
/** The name the file is downloaded under. New after each edit: a browser renames
 *  a second "policy.json", and the commands would install the first. */
let fileName = "policy.json";

function el(tag, props = {}, ...children) {
  const node = Object.assign(document.createElement(tag), props);
  node.append(...children.filter((child) => child !== null && child !== undefined));
  return node;
}

class ConsoleError extends Error {
  constructor(message, status) {
    super(message);
    this.status = status;
  }
}

async function api(path, body) {
  let response;
  try {
    response = await fetch(path, {
      method: body === undefined ? "GET" : "POST",
      headers: { Authorization: `Bearer ${sessionStorage.getItem(TOKEN) ?? ""}` },
      body,
    });
  } catch {
    throw new ConsoleError("Waylode's console has stopped. Open it again from Waylode. Copy the policy first if you were editing one.", 0);
  }
  const answer = await response.json().catch(() => ({ error: `Unexpected answer (${response.status})` }));
  if (!response.ok) throw new ConsoleError(answer.error, response.status);
  return answer;
}

function fatal(error) {
  $("fatal").textContent = error ? error.message : "";
  $("fatal").hidden = !error;
}

/** Trades the one-time code in the address for a token, and drops the code. */
async function signIn() {
  const code = location.hash.slice(1);
  if (!code) return;
  history.replaceState(null, "", location.pathname);
  const { token } = await api("/api/session", JSON.stringify({ code }));
  sessionStorage.setItem(TOKEN, token);
}

// ---- This machine

const STATES = {
  unmanaged: "No policy file is installed.",
  managed: "A policy is in force.",
  rejected: "The policy was rejected. Updates are blocked and lockable settings cannot be changed until it is fixed.",
  unsupported: "Waylode does not read organization policy files on this operating system. You can still write one here for other machines.",
};

function table(headings, rows) {
  return el("table", {},
    el("thead", {}, el("tr", {}, ...headings.map((text) => el("th", { scope: "col", textContent: text })))),
    el("tbody", {}, ...rows.map((cells) => el("tr", {}, ...cells.map((cell) =>
      cell instanceof Node ? el("td", {}, cell) : el("td", { textContent: cell }))))));
}

function list(items) {
  return el("ul", {}, ...items.map((text) => el("li", { textContent: text })));
}

function renderStatus() {
  const { status } = state;
  const { floor } = status;
  const tone = status.state === "rejected" ? "danger" : status.state === "managed" ? "ok" : "";
  const facts = [["Policy", status.path ?? `Looked for in ${status.searched_paths.join(", ") || "no folder"}`]];
  if (status.state !== "unsupported") {
    facts.push(["Updates", status.state === "rejected" ? "Blocked while the policy is rejected" : status.updates_disabled ? "Turned off" : "Allowed"]);
  }
  if (status.pinned_channel) facts.push(["Update channel", status.pinned_channel]);
  if (status.custom_update_base_url) facts.push(["Update server", status.custom_update_base_url]);
  const floorText = floor.error
    ? `Could not be verified, so new sessions are refused: ${floor.error}`
    : floor.min_posture
      ? `At least ${floor.min_posture}${floor.org_id ? `, set by ${floor.org_id}` : ""}${floor.trust_level === "local_advisory" ? " (advisory: read from this person's own folder)" : ""}`
      : "None";
  facts.push(["Minimum isolation", floorText]);

  $("status-body").replaceChildren(
    el("div", { className: "card" },
      el("p", { className: tone, textContent: STATES[status.state] }),
      status.reason ? el("p", { className: "danger", textContent: status.reason }) : null,
      table(["Setting", "Value"], facts)),
    el("div", { className: "card" }, el("h3", { textContent: "Locked settings" }),
      status.locked_settings.length
        ? table(["Setting", "Name in the file", "Locked to"], status.locked_settings.map((lock) => [
            lock.label, el("code", { textContent: lock.path }), el("code", { textContent: lock.value })]))
        : el("p", { className: "muted", textContent: "None." })),
  );
  if (status.problems.length) {
    $("status-body").append(el("div", { className: "card warn-edge" },
      el("h3", { textContent: "Not in force" }), list(status.problems)));
  }
  if (floor.violations.length) {
    $("status-body").append(el("div", { className: "card" },
      el("h3", { textContent: "Isolation settings raised to the minimum" }), list(floor.violations)));
  }
}

async function loadState() {
  state = await api("/api/state");
  $("about").textContent = `Served by Waylode ${state.version} on this machine only.`;
  $("start-installed").disabled = !state.policy;
  renderStatus();
}

// ---- Policy editor

const isObject = (value) => typeof value === "object" && value !== null && !Array.isArray(value);
const own = (object, key) => (isObject(object) && Object.hasOwn(object, key) ? object[key] : undefined);

/** A lock in its block, or under its whole name ("mcp.terminal"), which counts too. */
function getLock(path) {
  const nested = path.split(".").reduce(own, policy.locked_tool_config);
  return nested === undefined ? own(policy.locked_tool_config, path) : nested;
}

function setLock(path, value) {
  const locks = isObject(policy.locked_tool_config) ? policy.locked_tool_config : {};
  delete locks[path];
  const [first, second] = path.split(".");
  if (second === undefined) {
    if (value === undefined) delete locks[first];
    else locks[first] = value;
  } else {
    const block = isObject(locks[first]) ? locks[first] : {};
    if (value === undefined) delete block[second];
    else block[second] = value;
    if (Object.keys(block).length) locks[first] = block;
    else delete locks[first];
  }
  setKey("locked_tool_config", Object.keys(locks).length ? locks : undefined);
}

function setKey(key, value) {
  if (value === undefined) delete policy[key];
  else policy[key] = value;
}

const valueName = (value) => (value === true ? "On" : value === false ? "Off" : String(value));

/** A select over JSON values, "" being unset. A value it does not offer is kept and named. */
function choice(label, hint, unset, choices, current, onChange) {
  const options = choices.map((value) => [JSON.stringify(value), valueName(value)]);
  const now = current === undefined ? "" : JSON.stringify(current);
  if (now !== "" && !options.some(([key]) => key === now)) options.push([now, `${now} (from the file)`]);
  const select = el("select", {}, el("option", { value: "", textContent: unset }),
    ...options.map(([value, textContent]) => el("option", { value, textContent })));
  select.value = now;
  select.addEventListener("change", () => onChange(select.value === "" ? undefined : JSON.parse(select.value)));
  return el("label", { className: "field" },
    el("span", {}, label, el("small", { className: "muted mono", textContent: hint })), select);
}

function renderForm() {
  const update = (key) => (value) => { setKey(key, value); changed(); };
  const url = el("input", { type: "url", placeholder: "https://", spellcheck: false, value: policy.custom_update_base_url ?? "" });
  url.addEventListener("input", () => update("custom_update_base_url")(url.value.trim() || undefined));
  $("updates").replaceChildren($("updates").firstElementChild,
    choice("Update checks and installs", "updates_disabled", "Not decided", [true, false], policy.updates_disabled, update("updates_disabled")),
    choice("Update channel", "pinned_channel", "Person chooses", state.channels, policy.pinned_channel, update("pinned_channel")),
    el("label", { className: "field" }, el("span", {}, "Update server", el("small", { className: "muted mono", textContent: "custom_update_base_url" })), url));
  for (const option of $("updates").querySelectorAll("select")[0].options) {
    if (option.value === "true") option.textContent = "Turned off";
    if (option.value === "false") option.textContent = "Allowed";
  }

  $("settings").replaceChildren($("settings").firstElementChild,
    ...state.settings.filter((setting) => setting.path !== FEATURES).map((setting) =>
      choice(setting.label, setting.path, "Not locked", setting.choices, getLock(setting.path), (value) => {
        setLock(setting.path, value);
        changed();
      })));

  const listed = getLock(FEATURES);
  const off = Array.isArray(listed) ? listed : [];
  const ids = [...state.features, ...off.filter((id) => typeof id === "string" && !state.features.includes(id))];
  $("features").replaceChildren(...[...$("features").children].slice(0, 2),
    el("div", { className: "checks" }, ...ids.map((id) => {
      const box = el("input", { type: "checkbox", checked: off.includes(id) });
      box.addEventListener("change", () => {
        const now = getLock(FEATURES);
        const rest = (Array.isArray(now) ? now : []).filter((other) => other !== id);
        if (box.checked) rest.push(id);
        setLock(FEATURES, rest.length ? rest : undefined);
        changed();
      });
      return el("label", { className: "mono" }, box, id);
    })));
}

const policyText = () => `${JSON.stringify(policy, null, 2)}\n`;

/** Every leaf of a policy by its path, which is a JSON list since a key can hold a dot. */
function leaves(value, path = [], out = new Map()) {
  if (isObject(value) && (Object.keys(value).length || !path.length)) {
    for (const [key, child] of Object.entries(value)) leaves(child, [...path, key], out);
  } else out.set(JSON.stringify(path), JSON.stringify(value));
  return out;
}

const pathName = (path) => JSON.parse(path).map((key) => (key.includes(".") ? JSON.stringify(key) : key)).join(".");

function renderChanges() {
  if (!state.policy || !checked) return $("changes").replaceChildren();
  const before = leaves(state.policy);
  const after = leaves(checked);
  const lines = [...new Set([...before.keys(), ...after.keys()])]
    .filter((path) => before.get(path) !== after.get(path))
    .map((path) => `${pathName(path)}: ${before.get(path) ?? "not set"} → ${after.get(path) ?? "not set"}`);
  $("changes").replaceChildren(el("div", {},
    el("strong", { textContent: lines.length ? "Changes from the installed policy" : "Same as the installed policy" }),
    lines.length ? list(lines) : null));
}

let checkRun = 0;
let checkTimer = 0;

function changed(byPerson = true) {
  if (byPerson) edited = true;
  $("json").textContent = policyText();
  fileName = `policy-${new Date().toISOString().replace(/\D/g, "")}.json`;
  renderInstall();
  $("download").disabled = true;
  const run = ++checkRun;
  clearTimeout(checkTimer);
  checkTimer = setTimeout(async () => {
    let answer;
    try {
      answer = await api("/api/check", policyText());
    } catch (error) {
      if (run !== checkRun) return;
      checked = null;
      renderChanges();
      return $("check").replaceChildren(el("div", { className: "danger-edge" },
        el("strong", { className: "danger", textContent: "Could not check this policy" }), el("p", { textContent: error.message })));
    }
    if (run !== checkRun) return; // a newer edit is being checked
    checked = answer.policy;
    renderChanges();
    const [tone, title] = answer.error
      ? ["danger", "This policy would be rejected"]
      : answer.problems.length ? ["warn", "Part of this policy would not be in force"] : ["ok", "Valid: all of it would be in force"];
    $("check").replaceChildren(el("div", { className: `${tone}-edge` },
      el("strong", { className: tone, textContent: title }),
      answer.error ? el("p", { textContent: answer.error }) : null,
      answer.problems.length ? list(answer.problems) : null));
    $("download").disabled = Boolean(answer.error);
  }, 200);
}

function edit(next) {
  policy = next;
  edited = false;
  $("edit-error").hidden = true;
  renderForm();
  changed(false);
}

const mayDiscard = () => !edited || confirm("Discard the changes you made to this policy?");

async function openFile(file) {
  try {
    if (file.size > MAX_FILE_BYTES) throw new Error("it is over 1 MiB");
    const next = JSON.parse(await file.text());
    if (!isObject(next)) throw new Error("it is not a JSON object");
    if (Object.hasOwn(next, "locked_tool_config") && next.locked_tool_config !== null && !isObject(next.locked_tool_config)) {
      throw new Error("locked_tool_config is not an object");
    }
    edit(next);
  } catch (error) {
    $("edit-error").textContent = `Could not open ${file.name}: ${error.message}`;
    $("edit-error").hidden = false;
  }
}

const quoted = (path) => `'${path.replaceAll("'", "'\\''")}'`;

/** For PowerShell. Accounts are SIDs because their names are translated: 544 is
 *  Administrators, 545 Users and S-1-5-18 SYSTEM.
 *
 *  Any user can add folders to ProgramData, and swap one of theirs for a link at
 *  any moment. So permissions are set only on a folder made here: under a random
 *  name, and then renamed, which fails when the name is taken. One that is there
 *  already has to have exactly these permissions, and is not changed.
 *
 *  The installed policy is replaced last, by a copy that is already complete and
 *  has its access set, so a step that fails leaves it in force. */
function windowsInstall(path) {
  const literal = (text) => `'${text.replaceAll("'", "''")}'`;
  const folder = path.slice(0, path.lastIndexOf("\\"));
  const parent = folder.slice(0, folder.lastIndexOf("\\"));
  return `& {
  $ErrorActionPreference = 'Stop'
  $source = Convert-Path -LiteralPath ${literal(fileName)}
  function Set-Access { icacls @args | Out-Null; if ($LASTEXITCODE) { throw "icacls failed: $args" } }
  foreach ($dir in ${literal(parent)}, ${literal(folder)}) {
    if (-not (Test-Path -LiteralPath $dir)) {
      $new = "$dir.$([guid]::NewGuid())"
      New-Item -ItemType Directory $new | Out-Null
      try {
        Set-Access $new /setowner '*S-1-5-32-544'
        Set-Access $new /inheritance:r /grant:r '*S-1-5-32-544:(OI)(CI)F' '*S-1-5-18:(OI)(CI)F' '*S-1-5-32-545:(OI)(CI)RX'
        [IO.Directory]::Move($new, $dir)
      } catch {
        try { [IO.Directory]::Delete($new) } catch { }
        throw
      }
    }
    $other = (Get-Acl -LiteralPath $dir).Sddl -replace '\\(A;OICI;(FA;;;(BA|SY)|0x1200a9;;;BU)\\)'
    if ($other -notmatch '^O:(BA|SY)(G:[^:]*)?D:P(AI|AR)*$') { throw "$dir has other permissions than these commands set ($other). Look at what is in it, delete it and run this again" }
    if ((Get-Item -Force -LiteralPath $dir).Attributes.HasFlag([IO.FileAttributes]::ReparsePoint)) { throw "$dir is a link" }
  }
  $file = ${literal(path)}
  if (Test-Path -LiteralPath $file -PathType Container) { throw "$file is a folder" }
  $new = "$file.$([guid]::NewGuid())"
  try {
    Copy-Item -LiteralPath $source $new
    Set-Access $new /setowner '*S-1-5-32-544'
    Set-Access $new /reset
    Move-Item -Force -LiteralPath $new $file
  } catch {
    Remove-Item -Force -ErrorAction SilentlyContinue -LiteralPath $new
    throw
  }
}
wl policy status`;
}

function renderInstall() {
  const path = state.install_path;
  $("install").hidden = !path;
  if (!path) return;
  if (state.windows) return void ($("commands").textContent = windowsInstall(path));
  const group = state.macos ? "wheel" : "root";
  const folder = path.slice(0, path.lastIndexOf("/"));
  const parent = folder.slice(0, folder.lastIndexOf("/"));
  // The folder above has to be root's too; a system folder already is.
  const folders = (state.macos ? [parent, folder] : [folder]).map(quoted).join(" ");
  $("commands").textContent = [
    `sudo install -d -m 755 -o root -g ${group} ${folders}`,
    `sudo install -m 644 -o root -g ${group} ${fileName} ${quoted(path)}`,
    "wl policy status",
  ].join("\n");
}

// ---- Activity

const LOGS = {
  egress: {
    fine: "allowed",
    columns: { Time: "timestamp_secs", Decision: "decision", Method: "method", Host: "target_host", Detail: "detail" },
  },
  signing: {
    fine: "signed",
    columns: { Time: "timestamp_secs", Decision: "decision", Object: "object_kind", Repository: "repo_root", Session: "lane_id", Detail: "detail" },
  },
};

function shownEntries() {
  const log = LOGS[$("log").value];
  const wanted = $("filter").value.trim().toLowerCase();
  return (audit?.[$("log").value] ?? []).filter((entry) =>
    ($("outcome").value === "all" || entry.decision !== log.fine) &&
    (!wanted || Object.values(entry).some((value) => String(value).toLowerCase().includes(wanted))));
}

function renderActivity() {
  const log = LOGS[$("log").value];
  const all = audit?.[$("log").value] ?? [];
  const entries = shownEntries();
  // Without logs, the line keeps saying why.
  if (audit) $("activity-count").textContent = `Showing ${entries.length} of ${all.length} recent entries, newest first.`;
  $("export-csv").disabled = $("export-json").disabled = entries.length === 0;
  $("activity-body").replaceChildren(...(entries.length ? [table(Object.keys(log.columns), entries.map((entry) =>
    Object.values(log.columns).map((key) => {
      if (key === "timestamp_secs") return el("span", { textContent: new Date(entry[key] * 1000).toLocaleString() });
      const text = String(entry[key]);
      if (key !== "decision") return text;
      return el("span", { className: text === log.fine ? "ok" : "danger", textContent: text.replaceAll("_", " ") });
    })))] : []));
}

async function loadActivity() {
  if (!state.audit) {
    $("activity-count").textContent = "Open this page from Settings in the app to see its logs. The console started by the wl command runs no sessions.";
    return;
  }
  $("activity-count").textContent = "Reading…";
  try {
    audit = await api("/api/audit");
    renderActivity();
  } catch (error) {
    // What was read before stays: the process that held it may be gone.
    renderActivity();
    $("activity-count").textContent = `Could not read the logs: ${error.message}${audit ? " The entries below are from the last time they were read." : ""}`;
  }
}

function save(name, type, text) {
  const url = URL.createObjectURL(new Blob([text], { type }));
  el("a", { href: url, download: name }).click();
  setTimeout(() => URL.revokeObjectURL(url), 10_000);
}

/** One CSV cell. A leading =, +, - or @ would run as a formula in a spreadsheet. */
function csvCell(value) {
  const text = String(value);
  return `"${(/^[=+\-@\t\r]/.test(text) ? `'${text}` : text).replaceAll('"', '""')}"`;
}

function exportCsv() {
  const entries = shownEntries();
  const keys = Object.keys(entries[0]);
  const rows = entries.map((entry) => keys.map((key) =>
    csvCell(key === "timestamp_secs" ? new Date(entry[key] * 1000).toISOString() : entry[key])).join(","));
  const names = keys.map((key) => (key === "timestamp_secs" ? "time" : key)).join(",");
  save(`waylode-${$("log").value}.csv`, "text/csv", `${[names, ...rows].join("\r\n")}\r\n`);
}

// ---- Page

const tabs = [...document.querySelectorAll('[role="tab"]')];

function selectTab(tab) {
  for (const other of tabs) {
    const on = other === tab;
    other.setAttribute("aria-selected", String(on));
    other.tabIndex = on ? 0 : -1;
    $(other.getAttribute("aria-controls")).hidden = !on;
  }
  if (tab.id === "tab-activity" && state && !audit) void loadActivity();
}

for (const [at, tab] of tabs.entries()) {
  tab.addEventListener("click", () => selectTab(tab));
  tab.addEventListener("keydown", (event) => {
    const step = { ArrowRight: 1, ArrowLeft: -1 }[event.key];
    if (!step) return;
    const next = tabs[(at + step + tabs.length) % tabs.length];
    selectTab(next);
    next.focus();
  });
}

async function copy(button, text) {
  let said = "Copied";
  try {
    await navigator.clipboard.writeText(text);
  } catch {
    said = "Copy failed";
  }
  button.textContent = said;
  setTimeout(() => { button.textContent = "Copy"; }, 1500);
}

$("form").addEventListener("submit", (event) => event.preventDefault());
$("start-new").addEventListener("click", () => { if (mayDiscard()) edit({ schema_version: 1 }); });
$("start-installed").addEventListener("click", () => { if (mayDiscard()) edit(structuredClone(state.policy)); });
$("start-file").addEventListener("click", () => $("file").click());
$("file").addEventListener("change", () => {
  const [file] = $("file").files;
  // Asked here: a browser opens the chooser only straight from the click.
  if (file && mayDiscard()) void openFile(file);
  $("file").value = "";
});
$("copy-json").addEventListener("click", () => void copy($("copy-json"), policyText()));
$("copy-install").addEventListener("click", () => void copy($("copy-install"), $("commands").textContent));
$("download").addEventListener("click", () => { save(fileName, "application/json", policyText()); edited = false; });
$("activity-refresh").addEventListener("click", () => void loadActivity());
for (const id of ["log", "outcome"]) $(id).addEventListener("change", renderActivity);
$("filter").addEventListener("input", renderActivity);
$("export-csv").addEventListener("click", exportCsv);
$("export-json").addEventListener("click", () =>
  save(`waylode-${$("log").value}.json`, "application/json", `${JSON.stringify(shownEntries(), null, 2)}\n`));
$("status-refresh").addEventListener("click", async () => {
  try {
    await loadState();
    renderChanges();
    fatal(null);
  } catch (error) {
    fatal(error);
  }
});
addEventListener("beforeunload", (event) => { if (edited) event.preventDefault(); });

(async () => {
  try {
    await signIn();
    await loadState();
    edit(state.policy ? structuredClone(state.policy) : { schema_version: 1 });
    const open = tabs.find((tab) => tab.getAttribute("aria-selected") === "true");
    if (open.id === "tab-activity") void loadActivity();
  } catch (error) {
    fatal(error);
    $("status-body").replaceChildren();
    for (const tab of tabs) tab.disabled = true;
  }
})();
