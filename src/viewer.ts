// Mirroring viewer: receives H.264 (AVCC) access units from the Rust side over a binary
// channel and decodes them with WebCodecs (hardware accelerated in WebView2).
//
// Frames carry a presentation delay (A/V sync): decoded frames are held until their time
// and drawn on the next animation frame.

import { Channel, invoke } from "@tauri-apps/api/core";
import { getCurrentWindow } from "@tauri-apps/api/window";

const MSG_CONFIG = 1;
const MSG_FRAME = 2;
const MSG_PAUSED = 3;
const MSG_RESUMED = 4;
const MSG_RESET = 5;

/** Frames due within this many ms are drawn right away. */
const DRAW_EARLY_MS = 4;
/** Safety cap on held frames (e.g. if delays become unreasonably large). */
const MAX_PENDING = 90;

const canvas = document.getElementById("screen") as HTMLCanvasElement;
const ctx = canvas.getContext("2d", { alpha: false, desynchronized: true })!;
const overlay = document.getElementById("overlay") as HTMLDivElement;
const overlayText = document.getElementById("overlayText") as HTMLSpanElement;
const spinner = overlay.querySelector(".spinner") as HTMLDivElement;
const appWindow = getCurrentWindow();

let decoder: VideoDecoder | null = null;
let decoderConfig: VideoDecoderConfig | null = null;
let currentAvcc: Uint8Array | null = null;
let needKeyframe = true;
let hasPicture = false;
const pending: VideoFrame[] = [];
let rafScheduled = false;

/**
 * Shows a message over the video. When a picture is already on screen (e.g. the device
 * was locked) it stays visible, grayed out, behind the message.
 */
function setOverlay(text: string | null, busy = true) {
  if (text === null) {
    overlay.classList.add("hidden");
    canvas.classList.remove("dimmed");
    return;
  }
  overlayText.textContent = text;
  spinner.classList.toggle("hidden", !busy);
  overlay.classList.remove("hidden");
  canvas.classList.toggle("dimmed", hasPicture);
}

function hex2(n: number) {
  return n.toString(16).padStart(2, "0");
}

/** avc1.PPCCLL from the avcC record (profile, compatibility, level). */
function codecString(avcc: Uint8Array) {
  return `avc1.${hex2(avcc[1])}${hex2(avcc[2])}${hex2(avcc[3])}`;
}

function sameBytes(a: Uint8Array | null, b: Uint8Array) {
  if (!a || a.length !== b.length) return false;
  for (let i = 0; i < a.length; i++) if (a[i] !== b[i]) return false;
  return true;
}

function dropPending() {
  for (const f of pending.splice(0)) f.close();
}

function closeDecoder() {
  if (decoder && decoder.state !== "closed") decoder.close();
  decoder = null;
  needKeyframe = true;
  dropPending();
}

function draw(frame: VideoFrame) {
  if (canvas.width !== frame.displayWidth || canvas.height !== frame.displayHeight) {
    canvas.width = frame.displayWidth;
    canvas.height = frame.displayHeight;
  }
  ctx.drawImage(frame, 0, 0);
  frame.close();
  if (!hasPicture || !overlay.classList.contains("hidden")) {
    hasPicture = true;
    setOverlay(null);
  }
}

/** Draws the newest frame that is due; frames that were overtaken are skipped. */
function renderDue() {
  rafScheduled = false;
  const now = performance.now();
  let due: VideoFrame | null = null;
  while (pending.length && pending[0].timestamp / 1000 <= now + DRAW_EARLY_MS) {
    due?.close();
    due = pending.shift()!;
  }
  if (due) draw(due);
  if (pending.length) scheduleRender();
}

function scheduleRender() {
  if (!rafScheduled) {
    rafScheduled = true;
    requestAnimationFrame(renderDue);
  }
}

function onDecoded(frame: VideoFrame) {
  const dueIn = frame.timestamp / 1000 - performance.now();
  if (dueIn <= DRAW_EARLY_MS && pending.length === 0) {
    draw(frame);
    return;
  }
  pending.push(frame);
  while (pending.length > MAX_PENDING) draw(pending.shift()!);
  scheduleRender();
}

function createDecoder(config: VideoDecoderConfig) {
  closeDecoder();
  decoder = new VideoDecoder({
    output: onDecoded,
    error(e) {
      console.error("video decoder error", e);
      // Recreate and wait for the next keyframe.
      if (decoderConfig) createDecoder(decoderConfig);
    },
  });
  decoder.configure(config);
}

function handleMessage(buf: ArrayBuffer) {
  const view = new DataView(buf);
  switch (view.getUint8(0)) {
    case MSG_CONFIG: {
      const avcc = new Uint8Array(buf.slice(9));
      // An identical configuration (e.g. after unlocking the device) must not reset the
      // decoder: the stream continues with frames that reference earlier ones.
      if (sameBytes(currentAvcc, avcc) && decoder?.state === "configured") return;
      currentAvcc = avcc;
      decoderConfig = {
        codec: codecString(avcc),
        description: avcc,
        optimizeForLatency: true,
        hardwareAcceleration: "no-preference",
      };
      createDecoder(decoderConfig);
      break;
    }
    case MSG_FRAME: {
      if (!decoder || decoder.state !== "configured") return;
      const key = view.getUint8(1) === 1;
      if (needKeyframe && !key) return;
      needKeyframe = false;
      const delayMs = view.getUint32(2, true) / 1000;
      decoder.decode(
        new EncodedVideoChunk({
          type: key ? "key" : "delta",
          // The timestamp carries the wall-clock presentation time (µs).
          timestamp: Math.round((performance.now() + delayMs) * 1000),
          data: new Uint8Array(buf, 6),
        }),
      );
      break;
    }
    case MSG_PAUSED:
      dropPending();
      setOverlay("The device's screen is locked or asleep", false);
      break;
    case MSG_RESUMED:
      if (hasPicture) setOverlay(null);
      break;
    case MSG_RESET:
      closeDecoder();
      decoderConfig = null;
      currentAvcc = null;
      hasPicture = false;
      ctx.fillStyle = "#000";
      ctx.fillRect(0, 0, canvas.width, canvas.height);
      setOverlay("Waiting for video…");
      break;
  }
}

function toArrayBuffer(msg: unknown): ArrayBuffer | null {
  if (msg instanceof ArrayBuffer) return msg;
  if (msg instanceof Uint8Array) return msg.slice().buffer;
  if (Array.isArray(msg)) return new Uint8Array(msg as number[]).buffer;
  return null;
}

async function toggleFullscreen(force?: boolean) {
  const target = force ?? !(await appWindow.isFullscreen());
  await appWindow.setFullscreen(target);
}

window.addEventListener("dblclick", () => void toggleFullscreen());
window.addEventListener("keydown", (e) => {
  if (e.key === "F11") {
    e.preventDefault();
    void toggleFullscreen();
  } else if (e.key === "Escape") {
    void toggleFullscreen(false);
  }
});

async function main() {
  if (typeof VideoDecoder === "undefined") {
    setOverlay("This system's WebView2 does not support WebCodecs. Please update Microsoft Edge WebView2.", false);
    return;
  }
  const channel = new Channel<unknown>();
  channel.onmessage = (msg) => {
    const buf = toArrayBuffer(msg);
    if (buf) handleMessage(buf);
  };
  const client = await invoke<string | null>("viewer_attach", { channel });
  if (client) setOverlay(`Connecting to ${client}…`);
}

void main();
