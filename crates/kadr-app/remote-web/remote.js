"use strict";

const version = 1;
const fragment = location.hash;
const token = new URLSearchParams(fragment.slice(1)).get("pair");
let cleanAddress = true;
if (fragment) {
  try {
    history.replaceState(null, "", location.pathname + location.search);
  } catch {
    cleanAddress = false;
  }
}

const byId = (id) => document.getElementById(id);
const connection = byId("connection");
const notice = byId("notice");
const waiting = byId("waiting");
const pairing = byId("pairing");
const remote = byId("remote");
const pairForm = byId("pair-form");
const pin = byId("pin");
const pairSubmit = byId("pair-submit");
const retry = byId("retry");
const player = byId("player");
const pad = byId("pad");
const directionButtons = [...pad.querySelectorAll("[data-direction]")];
const back = byId("back");
const home = byId("home");
const search = byId("search");
const select = byId("select");
const editor = byId("editor");
const textValue = byId("text-value");
const submitText = byId("submit-text");
const editorStatus = byId("editor-status");
const seek = byId("seek");
const volume = byId("volume");
const play = byId("play");
const seekBack = byId("seek-back");
const seekForward = byId("seek-forward");
const mute = byId("mute");
const fullscreen = byId("fullscreen");
const volumeOptions = byId("volume-options");
const audioOptions = byId("audio-options");
const subtitleOptions = byId("subtitle-options");
const audioTrack = byId("audio-track");
const subtitleTrack = byId("subtitle-track");
const captions = byId("captions");
const playbackSheet = byId("playback-sheet");
const sheetContent = playbackSheet.querySelector(".sheet-content");

let socket = null;
let request = null;
let connectionDeadline;
let idleTimer;
let retryTimer;
let failures = 0;
let paired = false;
let ready = false;
let snapshot = null;
let actions = new Set();
let phase;
let suspendedAt = 0;

function deviceName() {
  const platform = navigator.userAgentData?.platform || navigator.platform;
  const mobile = navigator.userAgent.match(/iPhone|iPad|Android/)?.[0];
  const os = mobile || (/^Mac/.test(platform) && navigator.maxTouchPoints > 1 ? "iPad" :
    platform.match(/^Mac|^Win(?:dows)?|^Linux/)?.[0]);
  const label = os === "Win" ? "Windows" : os || "Kadr Remote";
  const suffix = crypto.getRandomValues(new Uint16Array(1))[0].toString(16).padStart(4, "0");
  return label + " " + suffix.toUpperCase();
}

const pairName = deviceName();

const isObject = (value) => value !== null && typeof value === "object" && !Array.isArray(value);
const isString = (value) => typeof value === "string";
const nullableString = (value) => value === null || isString(value);
const nullableNumber = (value) => value === null || Number.isFinite(value);

function validTracks(tracks) {
  return Array.isArray(tracks) && tracks.every((track) =>
    isObject(track) && isString(track.id) && isString(track.label) &&
    typeof track.selected === "boolean");
}

function validPlayback(playback) {
  return isObject(playback) && isString(playback.title) && nullableString(playback.episode) &&
    nullableNumber(playback.position) && nullableNumber(playback.duration) &&
    Number.isFinite(playback.volume) &&
    ["seekable", "paused", "muted", "buffering", "fullscreen"].every((key) =>
      typeof playback[key] === "boolean") &&
    validTracks(playback.audio_tracks) && validTracks(playback.subtitle_tracks);
}

function validState(state) {
  if (!isObject(state)) return false;
  const input = state.text_input;
  return isString(state.screen) && isString(state.screen_label) &&
    nullableString(state.active_title) && Array.isArray(state.actions) && state.actions.every(isString) &&
    (input === null || (isObject(input) && [input.id, input.label, input.text].every(isString))) &&
    (state.playback === null || validPlayback(state.playback));
}

function validError(message) {
  return isObject(message) && message.version === version && message.type === "error" &&
    isString(message.code);
}

function errorMessage(code) {
  switch (code) {
    case "invalid_pairing": return "That pairing code is invalid or expired. Get a fresh code in Kadr.";
    case "rate_limited": return "Too many attempts. Wait a moment and try again.";
    case "busy": return "Kadr is busy. Try again in a moment.";
    case "forbidden": return "Open the remote using the address shown in Kadr’s desktop settings.";
    case "unsupported_version": return "This remote and Kadr use different versions. Reload the page.";
    case "invalid_request": return "Kadr could not read the request.";
    case "invalid_command": return "Kadr could not read that control.";
    case "unavailable":
    case "action_unavailable":
    case "unsupported_action": return "That control is unavailable on the current screen.";
    default: return "Kadr could not complete the request.";
  }
}

function showNotice(message = "") {
  if (notice.textContent !== message) notice.textContent = message;
  notice.hidden = !message;
}

function status(label, tone) {
  const text = connection.firstElementChild;
  if (text.textContent !== label) text.textContent = label;
  connection.dataset.tone = tone;
}

function showPhase(next) {
  phase = next;
  pairing.hidden = next !== "pair" && next !== "pin";
  pin.disabled = next === "pin";
  pairSubmit.disabled = next === "pin";
  pairSubmit.textContent = next === "pin" ? "Pairing…" : "Pair remote";
  remote.hidden = !snapshot || !["connected", "reconnect", "offline"].includes(next);
  waiting.hidden = !pairing.hidden || !remote.hidden;

  switch (next) {
    case "pair":
      status("Unpaired", "off");
      break;
    case "pin":
    case "qr":
      status("Pairing", "waiting");
      byId("waiting-title").textContent = "Pairing with Kadr";
      byId("waiting-detail").textContent = "Checking the pairing code on your desktop.";
      break;
    case "connected":
      status("Connected", "good");
      break;
    case "reconnect":
      status("Reconnecting", "waiting");
      byId("waiting-title").textContent = "Reconnecting to Kadr";
      byId("waiting-detail").textContent = "Keep Kadr running and your phone on the same network.";
      break;
    case "offline":
      status("Offline", "error");
      byId("waiting-title").textContent = "Phone is offline";
      byId("waiting-detail").textContent = "Reconnect to the network your desktop is using.";
      break;
    case "displaced":
      status("Paused", "off");
      byId("waiting-title").textContent = "Remote open elsewhere";
      byId("waiting-detail").textContent = "Another window is using this paired remote.";
      break;
    default:
      status("Connecting", "waiting");
      byId("waiting-title").textContent = "Connecting to Kadr";
      byId("waiting-detail").textContent = "Looking for a paired desktop on this network.";
  }
  retry.textContent = next === "displaced" ? "Resume here" : "Try again";
  retry.hidden = next !== "reconnect" && next !== "offline" && next !== "displaced";
}

function stopConnection() {
  clearTimeout(connectionDeadline);
  clearTimeout(idleTimer);
  clearTimeout(retryTimer);
  request?.abort();
  request = null;
  const previous = socket;
  socket = null;
  ready = false;
  previous?.close();
  cancelGesture();
  resetText();
  cancelRangeEdits();
  if (snapshot) renderRemote();
}

function watchConnection() {
  clearTimeout(idleTimer);
  if (!document.hidden) idleTimer = setTimeout(scheduleReconnect, 40000);
}

function scheduleReconnect() {
  stopConnection();
  if (navigator.onLine === false) {
    showPhase("offline");
    return;
  }
  showPhase("reconnect");
  if (document.hidden) return;
  const delay = Math.min(8000, 400 * 2 ** Math.min(failures++, 5));
  retryTimer = setTimeout(connect, delay + Math.random() * 200);
}

async function connect() {
  stopConnection();
  if (navigator.onLine === false) {
    showPhase("offline");
    return;
  }
  showPhase(paired || failures ? "reconnect" : "connecting");
  const probe = new AbortController();
  request = probe;
  connectionDeadline = setTimeout(scheduleReconnect, 8000);
  try {
    const response = await fetch("/api/session", {
      credentials: "same-origin",
      cache: "no-store",
      signal: probe.signal,
    });
    if (request !== probe) return;
    request = null;
    if (response.status === 401) {
      clearTimeout(connectionDeadline);
      if (paired) showNotice("Your Kadr session ended. Pair again to continue.");
      paired = false;
      snapshot = null;
      failures = 0;
      showPhase("pair");
      return;
    }
    if (response.status !== 204) {
      scheduleReconnect();
      return;
    }
    paired = true;
    openSocket();
  } catch {
    if (!probe.signal.aborted) scheduleReconnect();
  }
}

function openSocket() {
  const url = new URL("/ws", location.href);
  url.protocol = location.protocol === "https:" ? "wss:" : "ws:";
  const current = new WebSocket(url);
  socket = current;
  // The browser answers WebSocket Ping frames automatically.
  current.addEventListener("message", (event) => {
    if (socket !== current) return;
    let message;
    try {
      if (typeof event.data === "string") message = JSON.parse(event.data);
    } catch {
      showNotice("Kadr sent an unreadable update.");
      return;
    }
    if (validError(message)) {
      showNotice(errorMessage(message.code));
      if (textFlight) settleTextFlight();
      return;
    }
    if (!isObject(message) || message.version !== version) {
      if (isObject(message)) showNotice(errorMessage("unsupported_version"));
      return;
    }
    if (message.type === "heartbeat") {
      if (ready) watchConnection();
      return;
    }
    if (message.type !== "state" || !validState(message.state)) return;
    watchConnection();
    if (!ready) {
      clearTimeout(connectionDeadline);
      failures = 0;
      ready = true;
      showNotice();
    }
    snapshot = message.state;
    actions = new Set(snapshot.actions);
    showPhase("connected");
    renderRemote();
  });
  current.addEventListener("close", (event) => {
    if (socket !== current) return;
    if (event.code === 4001) {
      stopConnection();
      snapshot = null;
      showNotice();
      showPhase("displaced");
    } else {
      scheduleReconnect();
    }
  });
}

async function pair(code, viaPin = false) {
  stopConnection();
  showNotice();
  showPhase(viaPin ? "pin" : "qr");
  const attempt = new AbortController();
  request = attempt;
  const timeout = setTimeout(() => attempt.abort(), 8000);
  try {
    const response = await fetch("/api/pair", {
      method: "POST",
      credentials: "same-origin",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify({ version, ...code, name: pairName }),
      signal: attempt.signal,
    });
    const body = await response.json().catch(() => null);
    if (request !== attempt) return;
    if (response.ok && isObject(body) && body.version === version && body.type === "paired") {
      pin.value = "";
      paired = true;
      failures = 0;
      connect();
      return;
    }
    showNotice(validError(body) ? errorMessage(body.code) : "Kadr could not pair this remote. Try again.");
  } catch {
    if (request !== attempt) return;
    showNotice("Could not reach Kadr to pair. Check your connection and try again.");
  } finally {
    clearTimeout(timeout);
    if (request === attempt) {
      request = null;
      if (viaPin) showPhase("pair");
      else connect();
    }
  }
}

pairForm.addEventListener("submit", (event) => {
  event.preventDefault();
  if (phase === "pair" && /^[0-9]{6}$/.test(pin.value)) pair({ pin: pin.value }, true);
});

retry.addEventListener("click", connect);
window.addEventListener("offline", () => {
  if (["connected", "connecting", "reconnect"].includes(phase)) scheduleReconnect();
});
window.addEventListener("online", () => {
  if (phase === "offline" || phase === "reconnect") connect();
});
window.addEventListener("pagehide", stopConnection);
window.addEventListener("pageshow", (event) => {
  if (event.persisted && cleanAddress && phase !== "displaced") connect();
});
document.addEventListener("visibilitychange", () => {
  if (document.hidden) {
    suspendedAt = Date.now();
    clearTimeout(idleTimer);
    cancelGesture();
  } else if (cleanAddress && (phase === "reconnect" || phase === "offline" ||
      (phase === "connected" && Date.now() - suspendedAt > 8000))) {
    connect();
  } else if (phase === "connected") {
    watchConnection();
  }
});

function can(command) {
  return ready && socket?.readyState === WebSocket.OPEN && actions.has(command);
}

function send(type, fields = {}, haptic = true) {
  if (!can(type)) return false;
  if (socket.bufferedAmount > 8192) {
    scheduleReconnect();
    return false;
  }
  try {
    socket.send(JSON.stringify({ version, type, ...fields }));
  } catch {
    scheduleReconnect();
    return false;
  }
  showNotice();
  if (haptic && typeof navigator.vibrate === "function") navigator.vibrate(8);
  return true;
}

function setPlaybackControl(control, availableActions) {
  control.hidden = !availableActions.some((action) => actions.has(action));
  control.disabled = !availableActions.some(can);
}

function renderRemote() {
  const { playback, screen_label: screenLabel, active_title: title, text_input: textInput } = snapshot;
  const contentTitle = playback?.title || title || screenLabel || "Kadr";
  const detail = playback?.episode || (screenLabel !== contentTitle ? screenLabel : "");
  const heading = byId("content-title");
  const subtitle = byId("content-detail");
  if (heading.textContent !== contentTitle) heading.textContent = contentTitle;
  if (subtitle.textContent !== detail) subtitle.textContent = detail;
  subtitle.hidden = !detail;

  back.disabled = !can("back");
  home.disabled = !can("home");
  search.disabled = !ready || (!can("search") && !textInput);
  const searchLabel = textInput && !isSearchInput(textInput.id) && textInput.id !== "home_search" ? "Keyboard" : "Search";
  search.setAttribute("aria-label", searchLabel);
  search.title = searchLabel;
  for (const button of directionButtons) {
    button.disabled = !can("navigate");
  }
  select.disabled = !can("select");
  if (gesture && (!ready || gesture.button?.disabled || (!gesture.button && !can("navigate")))) {
    cancelGesture();
  }

  player.hidden = !playback;
  if (playback) renderPlayback(playback);
  else if (playbackSheet.open) playbackSheet.close();
  if (ready) syncText(textInput);
}

back.addEventListener("click", () => send("back"));
home.addEventListener("click", () => send("home"));

const swipeThreshold = 24;
let gesture = null;

function cancelGesture() {
  if (!gesture) return;
  const previous = gesture;
  gesture = null;
  clearTimeout(previous.timer);
  previous.button?.removeAttribute("data-pressed");
  if (pad.hasPointerCapture(previous.id)) pad.releasePointerCapture(previous.id);
}

function padAction(button) {
  return button === select ? send("select") : send("navigate", { direction: button.dataset.direction });
}

pad.addEventListener("pointerdown", (event) => {
  if (gesture || !event.isPrimary || event.button !== 0 || (!can("navigate") && !can("select"))) return;
  const button = event.target.closest("button:enabled");
  event.preventDefault();
  pad.setPointerCapture(event.pointerId);
  const started = {
    id: event.pointerId,
    x: event.clientX,
    y: event.clientY,
    button,
    socket,
    moved: false,
    repeated: false,
  };
  gesture = started;
  button?.setAttribute("data-pressed", "");
  if (!button?.dataset.direction) return;

  const repeat = () => {
    if (gesture !== started || started.socket !== socket || !padAction(button)) {
      cancelGesture();
      return;
    }
    started.repeated = true;
    started.timer = setTimeout(repeat, 125);
  };
  started.timer = setTimeout(repeat, 380);
});

pad.addEventListener("pointermove", (event) => {
  if (gesture?.id !== event.pointerId || gesture.moved) return;
  if (Math.max(Math.abs(event.clientX - gesture.x), Math.abs(event.clientY - gesture.y)) >= swipeThreshold) {
    gesture.moved = true;
    clearTimeout(gesture.timer);
    gesture.button?.removeAttribute("data-pressed");
  }
});

pad.addEventListener("pointerup", (event) => {
  if (gesture?.id !== event.pointerId) return;
  const { x, y, button, moved, repeated, socket: origin } = gesture;
  cancelGesture();
  if (repeated || socket !== origin) return;
  const dx = event.clientX - x;
  const dy = event.clientY - y;
  if (Math.max(Math.abs(dx), Math.abs(dy)) >= swipeThreshold) {
    const direction = Math.abs(dx) >= Math.abs(dy) ? (dx < 0 ? "left" : "right") : (dy < 0 ? "up" : "down");
    send("navigate", { direction });
  } else if (button && !moved) {
    padAction(button);
  }
});

for (const eventName of ["pointercancel", "lostpointercapture"]) {
  pad.addEventListener(eventName, (event) => {
    if (gesture?.id === event.pointerId) cancelGesture();
  });
}

pad.addEventListener("contextmenu", (event) => event.preventDefault());
window.addEventListener("blur", cancelGesture);

for (const button of [...directionButtons, select]) {
  button.addEventListener("click", (event) => {
    // Keyboard and assistive activation have no preceding pad pointer gesture.
    if (event.detail === 0) padAction(button);
  });
}

const arrowKeys = { ArrowUp: "up", ArrowDown: "down", ArrowLeft: "left", ArrowRight: "right" };
pad.addEventListener("keydown", (event) => {
  if (!Object.hasOwn(arrowKeys, event.key)) return;
  if (send("navigate", { direction: arrowKeys[event.key] })) event.preventDefault();
});

const rangeEdits = new WeakMap();
const sheets = [
  { button: volumeOptions, panel: byId("volume-panel"), title: "Volume" },
  { button: audioOptions, panel: audioTrack, title: "Audio tracks" },
  { button: subtitleOptions, panel: byId("subtitle-panel"), title: "Subtitles" },
];
let openSheet = null;

for (const sheet of sheets) {
  sheet.button.addEventListener("click", () => {
    openSheet = sheet;
    byId("sheet-title").textContent = sheet.title;
    for (const item of sheets) item.panel.hidden = item !== sheet;
    sheetContent.scrollTop = 0;
    playbackSheet.showModal();
  });
}

playbackSheet.addEventListener("click", (event) => {
  if (event.target !== playbackSheet) return;
  const bounds = playbackSheet.getBoundingClientRect();
  if (event.clientY < bounds.top || event.clientX < bounds.left || event.clientX > bounds.right) {
    playbackSheet.close();
  }
});

playbackSheet.addEventListener("close", () => {
  if (playbackSheet.open) return;
  if (openSheet && !openSheet.button.disabled && !player.hidden) {
    openSheet.button.focus({ preventScroll: true });
  }
  openSheet = null;
});

function formatTime(seconds) {
  if (seconds === null) return "—";
  const total = Math.max(0, Math.floor(seconds));
  const hours = Math.floor(total / 3600);
  const minutes = Math.floor(total / 60) % 60;
  const remainder = String(total % 60).padStart(2, "0");
  if (hours) return hours + ":" + String(minutes).padStart(2, "0") + ":" + remainder;
  return minutes + ":" + remainder;
}

function setIcon(button, icon) {
  const use = button.querySelector("use");
  const href = "#" + icon;
  if (use.getAttribute("href") !== href) use.setAttribute("href", href);
}

function showRange(range, value) {
  const progress = 100 * value / Number(range.max);
  range.style.setProperty("--progress", Math.min(100, Math.max(0, progress)) + "%");
  if (range === seek) {
    byId("elapsed").textContent = formatTime(value);
    range.setAttribute("aria-valuetext", formatTime(value) + " of " + formatTime(snapshot.playback.duration));
  } else {
    byId("volume-value").textContent = value + "%";
    range.setAttribute("aria-valuetext", value + "%");
  }
}

function samePlayback(edit, playback) {
  return edit && edit.socket === socket && playback &&
    edit.title === playback.title && edit.episode === playback.episode;
}

function cancelRangeEdits() {
  for (const range of [seek, volume]) {
    const edit = rangeEdits.get(range);
    if (edit) edit.socket = null;
  }
}

function bindRange(range, action, field) {
  const begin = (event) => {
    const playback = snapshot?.playback;
    if (!range.disabled && can(action) && playback) {
      rangeEdits.set(range, {
        socket,
        title: playback.title,
        episode: playback.episode,
        pointer: event?.pointerId,
        preview: false,
      });
    }
  };
  range.addEventListener("pointerdown", begin);
  range.addEventListener("keydown", begin);
  window.addEventListener("pointerup", (event) => {
    const edit = rangeEdits.get(range);
    if (edit?.pointer === event.pointerId) edit.preview = false;
  });
  range.addEventListener("keyup", () => {
    const edit = rangeEdits.get(range);
    if (edit) edit.preview = false;
  });
  range.addEventListener("input", () => {
    if (!rangeEdits.has(range)) begin();
    const edit = rangeEdits.get(range);
    if (samePlayback(edit, snapshot?.playback)) {
      edit.preview = true;
      showRange(range, Number(range.value));
    }
  });
  range.addEventListener("change", () => {
    const edit = rangeEdits.get(range);
    rangeEdits.delete(range);
    if (!range.disabled && samePlayback(edit, snapshot?.playback)) {
      send(action, { [field]: Number(range.value) });
    }
  });
  range.addEventListener("pointercancel", () => {
    const edit = rangeEdits.get(range);
    if (edit) edit.socket = null;
    if (snapshot?.playback) renderPlayback(snapshot.playback);
  });
}

function updateTracks(list, tracks, command, allowOff = false) {
  const choices = tracks.map(({ id, label }) => ({ id, label }));
  const selected = tracks.findIndex((track) => track.selected) + Number(allowOff);
  if (allowOff) choices.unshift({ id: null, label: "Off" });

  const signature = JSON.stringify(choices);
  if (list.dataset.choices !== signature) {
    const focused = document.activeElement;
    const restoreFocus = list.contains(focused);
    list.replaceChildren(...choices.map(({ id, label }) => {
      const option = document.createElement("button");
      option.type = "button";
      option.className = "option";
      option.textContent = label;
      option.addEventListener("click", () => {
        if (send(command, { id })) playbackSheet.close();
      });
      return option;
    }));
    list.dataset.choices = signature;
    if (restoreFocus) (list.children[selected] ?? list.firstElementChild)?.focus({ preventScroll: true });
  }
  const usable = can(command);
  for (const [index, option] of [...list.children].entries()) {
    option.disabled = !usable;
    const pressed = String(index === selected);
    if (option.getAttribute("aria-pressed") !== pressed) option.setAttribute("aria-pressed", pressed);
  }
}

function renderPlayback(playback) {
  const duration = playback.duration !== null && playback.duration > 0 ? playback.duration : null;
  const maxSeek = Math.min(Number.MAX_SAFE_INTEGER, Math.floor(duration ?? 0));
  const seekable = playback.seekable && maxSeek > 0;
  const seekEdit = rangeEdits.get(seek);
  const volumeEdit = rangeEdits.get(volume);
  seek.disabled = !seekable || !can("seek_to");
  if (!seekEdit?.preview || !samePlayback(seekEdit, playback) || seek.disabled) {
    seek.max = String(Math.max(1, maxSeek));
    seek.value = duration === null ? "0" :
      String(Math.min(Number(seek.max), Math.max(0, Math.floor(playback.position ?? 0))));
    showRange(seek, Number(seek.value));
    if (playback.position === null) {
      byId("elapsed").textContent = "—";
      seek.setAttribute("aria-valuetext", "Unknown position");
    } else if (duration === null) {
      byId("elapsed").textContent = formatTime(playback.position);
      seek.setAttribute("aria-valuetext", formatTime(playback.position));
    }
  }
  byId("duration").textContent = formatTime(duration);
  byId("buffering").hidden = !playback.buffering;

  const relativeSeek = playback.seekable ? ["seek_relative"] : [];
  setPlaybackControl(seekBack, relativeSeek);
  setPlaybackControl(seekForward, relativeSeek);
  setPlaybackControl(play, ["toggle_playback"]);
  play.setAttribute("aria-label", playback.paused ? "Play" : "Pause");
  setIcon(play, playback.paused ? "i-play" : "i-pause");
  setPlaybackControl(volumeOptions, ["set_volume", "toggle_mute"]);
  setPlaybackControl(mute, ["toggle_mute"]);
  mute.setAttribute("aria-pressed", String(playback.muted));
  setIcon(mute, playback.muted ? "i-muted" : "i-volume");
  setIcon(volumeOptions, playback.muted ? "i-muted" : "i-volume");
  setPlaybackControl(fullscreen, ["toggle_fullscreen"]);
  fullscreen.setAttribute("aria-pressed", String(playback.fullscreen));
  setIcon(fullscreen, playback.fullscreen ? "i-exit-fullscreen" : "i-fullscreen");
  byId("volume-level").hidden = !actions.has("set_volume");
  volume.disabled = !can("set_volume");
  if (!volumeEdit?.preview || !samePlayback(volumeEdit, playback) || volume.disabled) {
    volume.value = String(Math.min(100, Math.max(0, Math.round(playback.volume))));
    showRange(volume, Number(volume.value));
  }

  const audioActions = playback.audio_tracks.length ? ["select_audio_track"] : [];
  const subtitleActions = playback.subtitle_tracks.length ? ["select_subtitle_track"] : [];
  setPlaybackControl(audioOptions, audioActions);
  setPlaybackControl(subtitleOptions, ["toggle_subtitles", ...subtitleActions]);
  subtitleTrack.hidden = !subtitleActions.some((action) => actions.has(action));
  if (!audioOptions.hidden) updateTracks(audioTrack, playback.audio_tracks, "select_audio_track");
  if (!subtitleTrack.hidden) updateTracks(subtitleTrack, playback.subtitle_tracks, "select_subtitle_track", true);
  setPlaybackControl(captions, ["toggle_subtitles"]);
  captions.setAttribute("aria-pressed", String(playback.subtitle_tracks.some((track) => track.selected)));
  if (playbackSheet.open && openSheet?.button.disabled) playbackSheet.close();
}

bindRange(seek, "seek_to", "seconds");
bindRange(volume, "set_volume", "volume");
play.addEventListener("click", () => send("toggle_playback"));
seekBack.addEventListener("click", () => send("seek_relative", { seconds: -10 }));
seekForward.addEventListener("click", () => send("seek_relative", { seconds: 10 }));
mute.addEventListener("click", () => send("toggle_mute"));
fullscreen.addEventListener("click", () => send("toggle_fullscreen"));
captions.addEventListener("click", () => send("toggle_subtitles"));

const textBytes = new TextEncoder();
const maxTextBytes = 2048;
let desktopText = null;
let textFlight = null;
let searchOpening = null;
let dismissedInput = null;
let composing = false;
let compositionConflict = false;

function isSearchInput(id) {
  return id === "quick_search" || id === "search";
}

function setEditorStatus(message = "") {
  if (editorStatus.textContent !== message) editorStatus.textContent = message;
  editorStatus.hidden = !message;
}

function showEditor(visible) {
  editor.hidden = !visible;
  search.setAttribute("aria-expanded", String(visible));
  positionEditor();
}

function positionEditor() {
  if (editor.hidden) return;
  const viewport = window.visualViewport;
  const inset = viewport?.scale === 1 ?
    Math.max(0, document.documentElement.clientHeight - viewport.height - viewport.offsetTop) : 0;
  editor.style.setProperty("--keyboard-inset", inset + "px");
}

window.visualViewport?.addEventListener("resize", positionEditor);
window.visualViewport?.addEventListener("scroll", positionEditor);

function clearTextFlight() {
  if (textFlight) clearTimeout(textFlight.timeout);
  textFlight = null;
}

function clearSearchOpening() {
  if (searchOpening) clearTimeout(searchOpening.timeout);
  searchOpening = null;
}

function setTextValue(value) {
  if (textValue.value !== value) textValue.value = value;
}

function resetText() {
  const focused = editor.contains(document.activeElement);
  const wasOpen = !editor.hidden;
  clearTextFlight();
  clearSearchOpening();
  desktopText = null;
  dismissedInput = null;
  composing = false;
  compositionConflict = false;
  showEditor(false);
  setTextValue("");
  setEditorStatus();
  submitText.disabled = true;
  if (wasOpen && focused && !search.disabled) search.focus({ preventScroll: true });
}

function draftProblem() {
  const text = textValue.value;
  if (/[\p{Cc}\u2028\u2029]/u.test(text)) return "Use a single line of text.";
  if (textBytes.encode(text).byteLength > maxTextBytes) return "This query is too long. Shorten it to send it to Kadr.";
  return "";
}

function updateEditor() {
  const problem = draftProblem();
  submitText.hidden = desktopText !== null && !actions.has("submit_text");
  submitText.disabled = !desktopText || !can("submit_text") || Boolean(problem);
  textValue.readOnly = desktopText !== null && !can("input_text");
  setEditorStatus(problem || (searchOpening ? "Opening desktop search…" : ""));
  return !problem;
}

function settleTextFlight() {
  clearTextFlight();
  if (composing) compositionConflict = true;
  else if (desktopText) setTextValue(desktopText.text);
  updateEditor();
}

function transmitText(text, intermediate) {
  if (!desktopText || !send("input_text", { text, input_id: desktopText.id }, false)) return false;
  clearTextFlight();
  const outstanding = { text, intermediate };
  outstanding.timeout = setTimeout(() => {
    if (textFlight !== outstanding) return;
    settleTextFlight();
    showNotice("Kadr did not confirm the text edit. Try again.");
  }, 2500);
  textFlight = outstanding;
  return true;
}

function flushText() {
  const valid = updateEditor();
  if (!desktopText || editor.hidden || composing || textFlight || !valid) return;
  if (textValue.value !== desktopText.text) transmitText(textValue.value);
}

function syncText(input) {
  if (!input) {
    if (!searchOpening) resetText();
    return;
  }
  if (desktopText?.id !== input.id) {
    // Keep early keystrokes only for Search on the socket where the gesture began.
    const opening = searchOpening?.socket === socket;
    const openedSearch = opening && isSearchInput(input.id);
    const retainDraft = openedSearch && (textValue.value || composing);
    const unfocus = !openedSearch && (desktopText || opening);
    clearSearchOpening();
    clearTextFlight();
    if (!retainDraft) {
      desktopText = null;
      composing = false;
      compositionConflict = false;
      if (unfocus) textValue.blur();
      setTextValue(input.text);
    }
    desktopText = input;
    byId("text-label").textContent = input.label;
    const searchField = isSearchInput(input.id) || input.id === "home_search";
    const numberField = input.id === "season" || input.id === "episode";
    textValue.inputMode = searchField ? "search" : (numberField ? "numeric" : "text");
    textValue.enterKeyHint = searchField ? "search" : "done";
    showEditor(dismissedInput !== input.id);
    flushText();
    return;
  }

  const previous = desktopText.text;
  desktopText = input;
  if (textFlight?.text === input.text) {
    clearTextFlight();
    flushText();
  } else if (previous !== input.text && textFlight?.intermediate !== input.text) {
    // A change from another controller or a desktop normalization takes precedence.
    settleTextFlight();
  } else {
    updateEditor();
  }
}

search.addEventListener("click", () => {
  if (desktopText) {
    dismissedInput = null;
    setTextValue(textFlight?.text ?? desktopText.text);
    showEditor(true);
    updateEditor();
    textValue.focus({ preventScroll: true });
    return;
  }
  if (searchOpening) {
    textValue.focus({ preventScroll: true });
    return;
  }
  if (!can("search")) return;
  byId("text-label").textContent = "Search";
  setTextValue("");
  textValue.readOnly = false;
  textValue.inputMode = "search";
  textValue.enterKeyHint = "search";
  showEditor(true);
  // Focus in the gesture handler so mobile browsers can open the system keyboard.
  textValue.focus({ preventScroll: true });
  if (!send("search")) {
    resetText();
    return;
  }
  searchOpening = {
    socket,
    timeout: setTimeout(() => {
      resetText();
      showNotice("Kadr did not open a search field. Try again.");
    }, 3500),
  };
  updateEditor();
});

function closeEditor() {
  dismissedInput = desktopText?.id ?? null;
  clearSearchOpening();
  composing = false;
  compositionConflict = false;
  showEditor(false);
  search.focus({ preventScroll: true });
}

byId("close-editor").addEventListener("click", closeEditor);

textValue.addEventListener("input", (event) => {
  if (!event.isComposing && document.activeElement === textValue) flushText();
});
textValue.addEventListener("compositionstart", () => {
  composing = true;
  compositionConflict = false;
});
textValue.addEventListener("compositionend", () => {
  composing = false;
  if ((compositionConflict || document.activeElement !== textValue) && desktopText) setTextValue(desktopText.text);
  compositionConflict = false;
  if (document.activeElement === textValue) flushText();
});
editor.addEventListener("keydown", (event) => {
  const inComposition = event.isComposing || event.keyCode === 229 || composing;
  if (event.key === "Escape" && !inComposition) {
    closeEditor();
    event.preventDefault();
  } else if (event.key === "Enter" && inComposition) {
    event.preventDefault();
  }
});
editor.addEventListener("submit", (event) => {
  event.preventDefault();
  if (composing || !desktopText || !can("submit_text") || draftProblem()) return;
  const text = textValue.value;
  const latest = textFlight?.text ?? desktopText.text;
  if (text !== latest && !transmitText(text, textFlight?.text)) return;
  if (send("submit_text", { input_id: desktopText.id })) textValue.blur();
});

if (!cleanAddress) {
  status("Pairing unavailable", "error");
  byId("waiting-title").textContent = "Open a fresh pairing link";
  byId("waiting-detail").textContent = "Your browser could not clear the pairing code from the address.";
} else if (token) {
  pair({ token });
} else {
  connect();
}
