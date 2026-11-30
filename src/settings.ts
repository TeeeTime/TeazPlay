// Settings window. Every change is saved immediately (text fields shortly after typing
// stops). Changes that would interrupt a running mirroring session are applied by the
// backend once the session ends; the window shows a notice meanwhile.

import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";

type AccessMode = "open" | "onscreenCode" | "password";
type Resolution = "720p" | "1080p" | "1440p" | "2160p";

interface Settings {
  receiverName: string;
  accessMode: AccessMode;
  password: string;
  resolution: Resolution;
  maxFps: number;
  fullscreenOnConnect: boolean;
  playAudio: boolean;
  audioDevice: string | null;
  autoUpdate: boolean;
  autostart: boolean;
}

interface ReceiverStatus {
  running: boolean;
  port: number | null;
  error: string | null;
  client: string | null;
  pendingChanges: boolean;
}

interface OutputDevice {
  id: string;
  name: string;
  isDefault: boolean;
}

interface SettingsView {
  settings: Settings;
  status: ReceiverStatus;
  version: string;
  deviceId: string;
}

/** Delay before text input is saved. */
const TEXT_SAVE_DELAY_MS = 700;

const $ = <T extends HTMLElement>(id: string) => document.getElementById(id) as T;

const form = $<HTMLFormElement>("form");
const receiverName = $<HTMLInputElement>("receiverName");
const resolution = $<HTMLSelectElement>("resolution");
const maxFps = $<HTMLSelectElement>("maxFps");
const audioDevice = $<HTMLSelectElement>("audioDevice");
const audioDeviceRow = $<HTMLLabelElement>("audioDeviceRow");
const fullscreenOnConnect = $<HTMLInputElement>("fullscreenOnConnect");
const playAudio = $<HTMLInputElement>("playAudio");
const password = $<HTMLInputElement>("password");
const passwordRow = $<HTMLLabelElement>("passwordRow");
const autostart = $<HTMLInputElement>("autostart");
const autoUpdate = $<HTMLInputElement>("autoUpdate");
const checkUpdates = $<HTMLButtonElement>("checkUpdates");
const version = $<HTMLSpanElement>("version");
const statusEl = $<HTMLParagraphElement>("status");
const pendingEl = $<HTMLParagraphElement>("pending");
const message = $<HTMLParagraphElement>("message");

/** Last successfully saved settings. */
let saved: Settings | null = null;
/** Name the receiver is currently advertised as (shown in the status line). */
let activeName = "";

function accessRadios(): HTMLInputElement[] {
  return Array.from(document.querySelectorAll<HTMLInputElement>('input[name="accessMode"]'));
}

function selectedAccess(): AccessMode {
  return (accessRadios().find((r) => r.checked)?.value as AccessMode) ?? "open";
}

function updateVisibility() {
  passwordRow.classList.toggle("hidden", selectedAccess() !== "password");
  audioDeviceRow.classList.toggle("hidden", !playAudio.checked);
}

function renderStatus(status: ReceiverStatus) {
  statusEl.className = "status";
  if (status.error) {
    statusEl.classList.add("error");
    statusEl.textContent = `Receiver could not start: ${status.error}`;
  } else if (status.client) {
    statusEl.classList.add("active");
    statusEl.textContent = `Mirroring from ${status.client}`;
  } else if (status.running) {
    statusEl.classList.add("ok");
    statusEl.textContent = `Ready – look for “${activeName}” in Screen Mirroring`;
  } else {
    statusEl.textContent = "Starting receiver…";
  }
  pendingEl.classList.toggle("hidden", !status.pendingChanges);
}

/** Fills all fields (only on load: later saves must not overwrite what the user types). */
function renderForm(view: SettingsView) {
  const s = view.settings;
  saved = s;
  receiverName.value = s.receiverName;
  resolution.value = s.resolution;
  maxFps.value = String(s.maxFps);
  fullscreenOnConnect.checked = s.fullscreenOnConnect;
  playAudio.checked = s.playAudio;
  password.value = s.password;
  autostart.checked = s.autostart;
  autoUpdate.checked = s.autoUpdate;
  for (const r of accessRadios()) r.checked = r.value === s.accessMode;
  updateVisibility();
  version.textContent = `Version ${view.version}`;
}

function collect(): Settings {
  return {
    receiverName: receiverName.value,
    accessMode: selectedAccess(),
    password: password.value,
    resolution: resolution.value as Resolution,
    maxFps: Number(maxFps.value),
    fullscreenOnConnect: fullscreenOnConnect.checked,
    playAudio: playAudio.checked,
    audioDevice: audioDevice.value || null,
    autoUpdate: autoUpdate.checked,
    autostart: autostart.checked,
  };
}

let messageTimer: number | undefined;
function showMessage(text: string, isError = false) {
  window.clearTimeout(messageTimer);
  message.textContent = text;
  message.classList.toggle("error", isError);
  if (text && !isError) messageTimer = window.setTimeout(() => (message.textContent = ""), 2000);
}

// --- Saving: one request at a time; changes made meanwhile are saved right after. --------

let saving = false;
let dirty = false;
let textTimer: number | undefined;

async function save() {
  window.clearTimeout(textTimer);
  if (saving) {
    dirty = true;
    return;
  }
  const settings = collect();
  if (saved && JSON.stringify(settings) === JSON.stringify(saved)) return;
  saving = true;
  try {
    const view = await invoke<SettingsView>("save_settings", { settings });
    saved = view.settings;
    if (!view.status.pendingChanges) activeName = saved.receiverName;
    renderStatus(view.status);
    showMessage("Saved");
  } catch (err) {
    showMessage(String(err), true);
    // A rejected autostart change: show the actual state again.
    if (saved && settings.autostart !== saved.autostart) autostart.checked = saved.autostart;
  } finally {
    saving = false;
    if (dirty) {
      dirty = false;
      void save();
    }
  }
}

function saveSoon() {
  window.clearTimeout(textTimer);
  textTimer = window.setTimeout(() => void save(), TEXT_SAVE_DELAY_MS);
}

// Text fields: save after a short pause and when leaving the field.
for (const input of [receiverName, password]) {
  input.addEventListener("input", saveSoon);
  input.addEventListener("blur", () => void save());
}
// Everything else: save on change.
form.addEventListener("change", (e) => {
  if (e.target === receiverName || e.target === password) return;
  updateVisibility();
  // Switching to password mode with an empty password: wait until one is typed.
  if (selectedAccess() === "password" && !password.value.trim()) {
    password.focus();
    showMessage("Enter a password to require it.");
    return;
  }
  void save();
});
form.addEventListener("submit", (e) => {
  e.preventDefault();
  void save();
});

// --- Audio devices ------------------------------------------------------------------------

/** Fills the device picker, keeping the current selection (even if it is unplugged). */
async function loadAudioDevices() {
  const selected = audioDevice.value || saved?.audioDevice || "";
  let devices: OutputDevice[] = [];
  try {
    devices = await invoke<OutputDevice[]>("list_audio_devices");
  } catch (err) {
    console.error("could not list audio devices", err);
  }
  const def = devices.find((d) => d.isDefault);
  const options = [new Option(def ? `Windows default (${def.name})` : "Windows default", "")];
  for (const d of devices) options.push(new Option(d.name, d.id));
  if (selected && !devices.some((d) => d.id === selected)) {
    options.push(new Option("Saved device (not connected – using Windows default)", selected));
  }
  audioDevice.replaceChildren(...options);
  audioDevice.value = selected;
}

// Headsets and speakers come and go; refresh the list whenever the window gets focus.
window.addEventListener("focus", () => void loadAudioDevices());

// --- Misc ---------------------------------------------------------------------------------

checkUpdates.addEventListener("click", async () => {
  checkUpdates.disabled = true;
  try {
    await invoke("check_for_updates");
  } finally {
    checkUpdates.disabled = false;
  }
});

void listen<ReceiverStatus>("status-changed", (e) => {
  // The receiver restarts with the saved name once pending changes are applied.
  if (!e.payload.pendingChanges && saved) activeName = saved.receiverName;
  renderStatus(e.payload);
});

invoke<SettingsView>("get_settings").then(
  (view) => {
    renderForm(view);
    activeName = view.settings.receiverName;
    renderStatus(view.status);
    void loadAudioDevices();
  },
  (err) => showMessage(String(err), true),
);
