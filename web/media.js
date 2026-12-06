"use strict";

(() => {
  const fragment = new URLSearchParams(location.hash.slice(1));
  const token = fragment.get("token") || "";
  const initialRoom = fragment.get("room") || "";
  const initialChannel = fragment.get("channel") || "";
  const embeddedMode = fragment.get("embedded") === "1";
  const embeddedClient = fragment.get("client") || "";
  const validEmbeddedClient = /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/i.test(embeddedClient);
  document.documentElement.dataset.host = embeddedMode ? "embedded" : "browser";
  const syntheticMode = new URLSearchParams(location.search).get("test") === "1";
  // The token stays only in this closure. Remove it from the visible/history URL.
  history.replaceState(null, "", location.pathname + location.search);
  const clientId = embeddedMode ? (validEmbeddedClient ? embeddedClient : "") : crypto.randomUUID();
  const MAX_REMOTE_PEERS = 7;
  const SOURCE_ORDER = ["audio", "camera", "screen"];
  const $ = (id) => document.getElementById(id);
  const ui = Object.fromEntries([
    "room-select", "channel-select", "join-button", "mic-select", "speaker-select",
    "camera-select", "quality-select", "quality-info", "ice-save", "ice-add", "ice-server-list", "ice-status", "relay-only", "ice-settings",
    "bridge-dot", "bridge-label", "call-title", "peer-count", "notice", "notice-text",
    "notice-close", "lease-conflict", "takeover-button", "empty-state", "screen-section",
    "screen-grid", "people-section", "people-grid", "mesh-label", "enable-audio",
    "stats-summary", "stats-list", "call-status", "capture-dot", "capture-title",
    "capture-description", "mic-button", "deafen-button", "camera-button", "screen-button",
    "leave-button", "media-route-select", "route-save", "route-description", "route-badge", "route-help", "fallback-p2p",
  ].map((id) => [id, $(id)]));

  if (embeddedMode) {
    // Move the existing controls, preserving all listeners/state and device choices.
    const actions = $("embedded-join-actions");
    actions.append(ui["join-button"]);
    const consent = document.querySelector(".permission-note");
    if (consent) actions.append(consent);
    const settings = document.querySelector(".sidebar-settings");
    if (settings) $("embedded-device-settings").append(settings);
    $("empty-state").querySelector("h2").textContent = "Ваша голосовая комната";
    $("empty-state").querySelector("h2 + p").textContent = "Нажмите «Войти», когда будете готовы. Можно подключиться первым и ждать друзей.";
  }

  let attached = false;
  let panelReady = false;
  let stopped = false;
  let attaching = false;
  let joining = false;
  let call = null;
  let view = null;
  let generation = 0;
  let cursor = 0;
  let stateTimer;
  let heartbeatTimer;
  let statsTimer;
  let eventLoopId = 0;
  let screenPending = false;
  let mediaBusy = false;
  let controlsRevision = 0;
  let dirtyControls = false;
  let selectedRoom = initialRoom;
  let selectedChannel = initialChannel;
  const controls = { mic: false, deafened: false, camera: false, screen: false };
  const local = { audio: null, camera: null, screen: null };
  const sourceRequests = { audio: 0, camera: 0, screen: 0 };
  const peers = new Map();
  const participantViews = new Map();
  const errors = [];
  let lastStoppedTracks = [];
  let localCard = null;
  let localScreenCard = null;
  let callLayout = "auto";
  let localSpeaking = false;
  let iceDraftDirty = false;
  let appliedIceSignature = "";
  let routeDraftDirty = false;
  let routeSwitchBusy = false;
  let iceRowSequence = 0;
  const iceRows = [];

  function notice(message, record = false) {
    const text = String(message).slice(0, 1200);
    ui["notice-text"].textContent = text;
    ui.notice.hidden = false;
    if (record) { errors.push(text); if (errors.length > 32) errors.shift(); }
  }

  function errorText(error) {
    if (error?.name === "NotAllowedError") return "Доступ к устройству или экрану не разрешён. Его можно включить повторно кнопкой.";
    if (error?.name === "NotFoundError") return "Выбранное устройство не найдено. Проверьте подключения и выберите другое.";
    if (error?.name === "NotReadableError") return "Устройство занято или недоступно операционной системе.";
    if (error?.name === "OverconstrainedError") return "Устройство не поддерживает выбранное качество. Выберите другой режим.";
    return String(error?.message || error || "Неизвестная ошибка").slice(0, 700);
  }

  class ApiError extends Error {
    constructor(status, message) { super(message); this.status = status; }
  }

  async function api(path, body, options = {}) {
    const controller = new AbortController();
    const timeout = setTimeout(() => controller.abort(), options.timeout || 5500);
    let response;
    try {
      const headers = { Authorization: `Bearer ${token}` };
      if (!options.attach) headers["X-Volna-Client"] = clientId;
      if (body !== undefined) headers["Content-Type"] = "application/json";
      response = await fetch(path, {
        method: body === undefined ? "GET" : "POST", headers,
        body: body === undefined ? undefined : JSON.stringify(body),
        credentials: "omit", cache: "no-store", mode: "same-origin",
        referrerPolicy: "no-referrer", signal: controller.signal,
        keepalive: Boolean(options.keepalive),
      });
    } catch (error) {
      if (!options.noFatal && attached) loseBridge("Локальное ядро недоступно. Захват устройств остановлен. Подключитесь снова после восстановления.");
      throw new ApiError(0, error?.name === "AbortError" ? "Локальное ядро не ответило вовремя." : "Нет связи с локальным ядром.");
    } finally { clearTimeout(timeout); }
    let result;
    try { result = await response.json(); } catch { result = {}; }
    if (!response.ok) {
      const message = typeof result.error === "string" ? result.error : `Ошибка локального API (${response.status}).`;
      if (!options.noFatal && attached && [401, 403, 409].includes(response.status)) {
        loseBridge(response.status === 409
          ? "Управление перешло другой панели или истекло. Все устройства выключены."
          : "Доступ к локальному ядру потерян. Откройте панель заново из Volna.");
      }
      throw new ApiError(response.status, message);
    }
    return result;
  }

  function command(data, options) {
    if (!attached) return Promise.reject(new Error("Панель не подключена к локальному ядру."));
    return api("/api/command", data, options);
  }

  function setBridgeLabel(text, good = false, bad = false) {
    ui["bridge-label"].textContent = text;
    ui["bridge-dot"].className = `status-dot${good ? " good" : bad ? " bad" : ""}`;
  }

  async function attach(force = false) {
    if (attaching || stopped) return;
    if (!token || token.length > 2048 || (embeddedMode && !validEmbeddedClient)) {
      setBridgeLabel("Нет токена локальной панели", false, true);
      notice("Откройте медиапанель кнопкой в приложении Volna. Доступ выдаётся только по локальной ссылке.");
      return;
    }
    attaching = true;
    panelReady = false;
    setBridgeLabel("Подключаем локальное ядро…");
    try {
      await api("/api/attach", { client_id: clientId, force }, { attach: true, noFatal: true });
      if (stopped) return;
      attached = true;
      ui["lease-conflict"].hidden = true;
      setBridgeLabel("Локальное ядро подключено", true);
      await refreshState();
      // Attach may publish an unscoped reset. Drain the initial cursor before
      // enabling join, so a delayed attach reset cannot terminate a new call.
      const initialEvents = await api(`/api/events?after=${cursor}`);
      if (!attached || stopped) return;
      if (Number.isSafeInteger(initialEvents.cursor)) cursor = initialEvents.cursor;
      panelReady = true;
      startLoops();
      void enumerateDevices();
    } catch (error) {
      attached = false;
      panelReady = false;
      if (error.status === 409) {
        ui["lease-conflict"].hidden = false;
        setBridgeLabel("Другой вкладке выдано управление", false, true);
      } else {
        setBridgeLabel("Локальное ядро недоступно", false, true);
        notice(errorText(error), true);
      }
    } finally { attaching = false; render(); }
  }

  function startLoops() {
    clearTimeout(stateTimer); clearTimeout(heartbeatTimer); clearTimeout(statsTimer);
    const loop = ++eventLoopId;
    const stateTick = async () => {
      if (!attached || stopped || loop !== eventLoopId) return;
      try { await refreshState(); } catch (error) {
        if (attached) loseBridge(errorText(error));
      }
      if (attached && loop === eventLoopId) stateTimer = setTimeout(stateTick, 1000);
    };
    const heartbeatTick = async () => {
      if (!attached || stopped || loop !== eventLoopId) return;
      if (call) {
        try { await command({ op: "heartbeat" }); if (dirtyControls) await pushControls(); }
        catch (error) { if (attached) notice(errorText(error), true); }
      }
      if (attached && loop === eventLoopId) heartbeatTimer = setTimeout(heartbeatTick, 3000);
    };
    const statsTick = async () => {
      if (!attached || stopped || loop !== eventLoopId) return;
      await updateStats();
      if (attached && loop === eventLoopId) statsTimer = setTimeout(statsTick, call ? 500 : 2000);
    };
    stateTimer = setTimeout(stateTick, 1000);
    heartbeatTimer = setTimeout(heartbeatTick, 3000);
    statsTimer = setTimeout(statsTick, 1000);
    void eventLoop(loop);
  }

  async function eventLoop(loop) {
    while (attached && !stopped && loop === eventLoopId) {
      try {
        const batch = await api(`/api/events?after=${cursor}`);
        if (!attached || loop !== eventLoopId) return;
        if (Number.isSafeInteger(batch.cursor)) cursor = batch.cursor;
        if (batch.reset && call) {
          await leaveCall();
          notice("Очередь сигнализации была сброшена. Устройства выключены; подключитесь к комнате снова.");
        }
        for (const item of Array.isArray(batch.events) ? batch.events : []) {
          if (!attached || loop !== eventLoopId) return;
          const event = item?.event;
          if (event?.type === "notice") notice(event.message || "Уведомление ядра");
          else if (event?.type === "reset" && call) {
            await leaveCall();
            notice("Звонок сброшен ядром. Устройства выключены.");
          } else if (event?.type === "signal") await receiveSignal(event);
        }
      } catch (error) {
        if (attached) loseBridge(errorText(error));
        return;
      }
    }
  }

  async function refreshState() {
    const expectedGeneration = generation;
    const expectedControls = controlsRevision;
    // Join increments generation before awaiting its native acknowledgement.
    // A GET started while that join waits can still contain call:null. Bind the
    // response to the exact call observed at request start as well, so it cannot
    // tear down the newly acknowledged session (or restore a replaced one).
    const expectedCall = call;
    const next = await api("/api/state");
    if (!attached || stopped || generation !== expectedGeneration || call !== expectedCall) return;
    if (!next || typeof next.peer !== "string" || !Array.isArray(next.rooms)) throw new Error("Ядро вернуло неизвестный формат состояния.");
    view = next;
    if (call && (!view.call || view.call.session !== call.session)) {
      stopLocalCall();
      notice("Звонок завершён ядром. Захват устройств остановлен.");
    }
    if (call && view.call?.session === call.session && controlsRevision === expectedControls && !dirtyControls) applyCoreControls();
    reconcilePeers();
    render();
  }

  function loseBridge(reason) {
    attached = false;
    panelReady = false;
    ++eventLoopId;
    clearTimeout(stateTimer); clearTimeout(heartbeatTimer); clearTimeout(statsTimer);
    stopLocalCall();
    setBridgeLabel("Связь с ядром потеряна", false, true);
    ui["lease-conflict"].hidden = false;
    notice(reason, true);
    render();
  }

  function stopSource(source) {
    sourceRequests[source] += 1;
    const entry = local[source];
    local[source] = null;
    if (entry) {
      for (const track of entry.stream.getTracks()) {
        track.stop();
        lastStoppedTracks.push({ kind: track.kind, source, readyState: track.readyState, enabled: track.enabled });
      }
      if (lastStoppedTracks.length > 32) lastStoppedTracks.splice(0, lastStoppedTracks.length - 32);
      try { entry.cleanup?.(); } catch { /* Captured tracks were already stopped. */ }
    }
    if (source === "audio") controls.mic = false;
    else controls[source] = false;
    controlsRevision += 1;
    for (const entry of peers.values()) {
      if (entry.transceivers[source]) void entry.transceivers[source].sender.replaceTrack(null).catch(() => {});
    }
  }

  function stopLocalCall() {
    ++generation;
    call = null;
    localSpeaking = false;
    joining = false;
    screenPending = false;
    for (const source of SOURCE_ORDER) stopSource(source);
    for (const entry of peers.values()) closePeer(entry);
    peers.clear(); participantViews.clear();
    controls.deafened = false;
    dirtyControls = false;
    if (localCard) localCard.root.remove();
    if (localScreenCard) localScreenCard.root.remove();
    localCard = null; localScreenCard = null;
    ui["enable-audio"].hidden = true;
    render();
  }

  async function leaveCall() {
    const restoreJoin = document.activeElement === ui["leave-button"];
    const hadCall = Boolean(call || view?.call);
    stopLocalCall();
    try {
      if (hadCall && attached) {
        await command({ op: "leave" });
        await refreshState();
      }
    } finally {
      if (restoreJoin && !ui["join-button"].disabled) ui["join-button"].focus({preventScroll:true});
    }
  }

  async function joinCall(room, channel, { captureAudio = true } = {}) {
    if (!attached || !panelReady || !view || joining) throw new Error("Сначала подключите панель к локальному ядру.");
    if (!room || !channel) throw new Error("Выберите сообщество и голосовой канал.");
    if (!view.rooms.some((r) => r.id === room && r.channels?.some((c) => c.id === channel))) throw new Error("Этот канал недоступен в текущем профиле.");
    if (call) await leaveCall();
    joining = true;
    const mine = ++generation;
    render();
    try {
      const result = await command({ op: "join", room, channel });
      if (generation !== mine || !attached) return;
      if (typeof result.session !== "string") throw new Error("Ядро не выдало идентификатор звонка.");
      call = { room, channel, session: result.session };
      selectedRoom = room; selectedChannel = channel;
      controls.mic = false; controls.deafened = false; controls.camera = false; controls.screen = false;
      await pushControls();
      if (generation !== mine || !call || !attached) return;
      if (captureAudio) {
        try { await startMicrophone(); } catch (error) { notice(errorText(error)); }
      }
      if (generation === mine && call) await refreshState();
    } catch (error) {
      if (generation === mine) stopLocalCall();
      throw error;
    } finally { if (generation === mine) joining = false; render(); }
  }

  function currentQuality() {
    return ui["quality-select"].value === "1080p30"
      ? { width: 1920, height: 1080, fps: 30, bitrate: 4_000_000 }
      : { width: 1280, height: 720, fps: 15, bitrate: 1_600_000 };
  }

  function micConstraints() {
    const audio = { echoCancellation: true, noiseSuppression: true, autoGainControl: true };
    if (ui["mic-select"].value) audio.deviceId = { exact: ui["mic-select"].value };
    return { audio, video: false };
  }

  async function installSource(source, stream, cleanup, expectedGeneration, sourceRequest) {
    if (!call || generation !== expectedGeneration || !attached || sourceRequests[source] !== sourceRequest) {
      stream.getTracks().forEach((track) => track.stop());
      cleanup?.();
      return false;
    }
    const track = source === "audio" ? stream.getAudioTracks()[0] : stream.getVideoTracks()[0];
    if (!track) { stream.getTracks().forEach((t) => t.stop()); cleanup?.(); throw new Error("Браузер не вернул ожидаемый медиатрек."); }
    stopSource(source);
    local[source] = { stream, track, cleanup };
    if (source === "audio") controls.mic = track.enabled;
    else {
      controls[source] = true;
      try { track.contentHint = source === "screen" ? "detail" : "motion"; } catch { /* Browser-specific hint. */ }
    }
    controlsRevision += 1;
    dirtyControls = true;
    track.addEventListener("ended", () => {
      if (local[source]?.track === track) {
        stopSource(source);
        render();
        void pushControls().catch((error) => notice(errorText(error), true));
      }
    }, { once: true });
    await Promise.all([...peers.values()].map((peer) => replaceSource(peer, source)));
    if (!call || generation !== expectedGeneration) return false;
    render();
    await pushControls();
    if (!syntheticMode) void enumerateDevices();
    return true;
  }

  async function startMicrophone({ enabled = true } = {}) {
    if (!call) throw new Error("Сначала войдите в голосовой канал.");
    const mine = generation;
    const request = ++sourceRequests.audio;
    if (syntheticMode) {
      const generated = syntheticAudio();
      generated.stream.getAudioTracks().forEach((track) => { track.enabled = enabled; });
      return installSource("audio", generated.stream, generated.cleanup, mine, request);
    }
    if (!navigator.mediaDevices?.getUserMedia) throw new Error("Этот браузер не поддерживает захват микрофона.");
    const stream = await navigator.mediaDevices.getUserMedia(micConstraints());
    stream.getAudioTracks().forEach((track) => { track.enabled = enabled; });
    return installSource("audio", stream, null, mine, request);
  }

  async function startCamera() {
    if (!call) throw new Error("Сначала войдите в голосовой канал.");
    const mine = generation;
    const request = ++sourceRequests.camera;
    if (syntheticMode) {
      const generated = syntheticVideo("camera");
      return installSource("camera", generated.stream, generated.cleanup, mine, request);
    }
    const video = { width: { ideal: 1280 }, height: { ideal: 720 }, frameRate: { ideal: 30, max: 30 } };
    if (ui["camera-select"].value) video.deviceId = { exact: ui["camera-select"].value };
    const stream = await navigator.mediaDevices.getUserMedia({ audio: false, video });
    return installSource("camera", stream, null, mine, request);
  }

  async function finishScreen(capturePromise, mine, request) {
    try {
      const stream = await capturePromise;
      await installSource("screen", stream, null, mine, request);
      updateQualityInfo();
    } finally { if (generation === mine) screenPending = false; render(); }
  }

  function clickScreen() {
    if (!call || screenPending) return;
    if (local.screen) { void stopScreen().catch((error) => notice(errorText(error), true)); return; }
    if (syntheticMode) {
      const request = ++sourceRequests.screen;
      const generated = syntheticVideo("screen");
      void installSource("screen", generated.stream, generated.cleanup, generation, request).catch((error) => notice(errorText(error), true));
      return;
    }
    if (!navigator.mediaDevices?.getDisplayMedia) { notice("Браузер не поддерживает выбор экрана. Откройте панель в актуальном Chromium браузере."); return; }
    screenPending = true;
    const mine = generation;
    const request = ++sourceRequests.screen;
    const quality = currentQuality();
    // This call is intentionally synchronous in the click handler, before any
    // await, so the browser retains transient user activation and owns the picker.
    let capture;
    try {
      capture = navigator.mediaDevices.getDisplayMedia({
        video: { width: { ideal: quality.width }, height: { ideal: quality.height }, frameRate: { ideal: quality.fps, max: quality.fps } },
        audio: false,
      });
    } catch (error) { screenPending = false; notice(errorText(error)); render(); return; }
    render();
    void finishScreen(capture, mine, request).catch((error) => notice(errorText(error)));
  }

  async function stopCamera() { stopSource("camera"); render(); if (call && attached) await pushControls(); }
  async function stopScreen() { stopSource("screen"); render(); updateQualityInfo(); if (call && attached) await pushControls(); }

  async function setControls(next) {
    if (!call) throw new Error("Вы вне звонка.");
    const mine = generation;
    const session = call.session;
    if (typeof next.mic === "boolean") {
      if (!next.mic) sourceRequests.audio += 1;
      if (next.mic && !local.audio) await startMicrophone();
      if (!call || generation !== mine || call.session !== session) return;
      controls.mic = Boolean(next.mic && local.audio);
      if (local.audio) local.audio.track.enabled = controls.mic;
    }
    if (typeof next.deafened === "boolean") {
      controls.deafened = next.deafened;
      for (const entry of peers.values()) entry.audio.muted = controls.deafened;
    }
    controlsRevision += 1;
    render();
    await pushControls();
  }

  async function pushControls() {
    if (!call || !attached) return Promise.resolve();
    const mine = generation;
    const session = call.session;
    dirtyControls = true;
    const revision = controlsRevision;
    await command({ op: "controls", mic: controls.mic, deafened: controls.deafened, camera: Boolean(local.camera), screen: Boolean(local.screen) });
    if (generation === mine && call?.session === session && controlsRevision === revision) dirtyControls = false;
  }

  function applyCoreControls() {
    const nextMic = Boolean(view.mic && local.audio?.track.readyState === "live");
    const nextDeafened = Boolean(view.deafened);
    if (controls.mic !== nextMic || controls.deafened !== nextDeafened) controlsRevision += 1;
    controls.mic = nextMic;
    controls.deafened = nextDeafened;
    if (local.audio) local.audio.track.enabled = nextMic;
    for (const entry of peers.values()) entry.audio.muted = nextDeafened;
    if (!view.camera && local.camera) stopSource("camera");
    if (!view.screen && local.screen) stopSource("screen");
    // A native unmute only enables an existing track. A missing microphone or
    // video source is never acquired as a side effect of a state refresh.
    if ((view.mic && !local.audio) || (view.camera && !local.camera) || (view.screen && !local.screen)) {
      void pushControls().catch((error) => notice(errorText(error), true));
    }
  }

  async function enumerateDevices() {
    if (!navigator.mediaDevices?.enumerateDevices || syntheticMode) return;
    try {
      const devices = await navigator.mediaDevices.enumerateDevices();
      for (const [selectId, kind, fallback] of [["mic-select", "audioinput", "Микрофон"], ["speaker-select", "audiooutput", "Динамики"], ["camera-select", "videoinput", "Камера"]]) {
        const select = ui[selectId];
        const selected = select.value;
        const options = [new Option("По умолчанию", "")];
        let index = 0;
        for (const device of devices.filter((d) => d.kind === kind && d.deviceId !== "default" && d.deviceId !== "communications")) {
          options.push(new Option(device.label || `${fallback} ${++index}`, device.deviceId));
        }
        select.replaceChildren(...options);
        if (options.some((option) => option.value === selected)) select.value = selected;
      }
      if (typeof HTMLMediaElement.prototype.setSinkId !== "function") {
        ui["speaker-select"].disabled = true;
        ui["speaker-select"].title = "Браузер использует системное устройство вывода.";
      }
    } catch (error) { notice(`Не удалось прочитать список устройств: ${errorText(error)}`); }
  }

  function configuredMediaRoute() { return view?.media_route === "direct" ? "direct" : "p2p"; }

  function normalizedIceServers() {
    const servers = Array.isArray(view?.ice_servers) ? view.ice_servers : [];
    if (servers.every((server) => typeof server === "string")) return servers.length ? [{ urls: [...servers], username: "", credential: "" }] : [];
    return servers.filter((server) => server && Array.isArray(server.urls)).map((server) => ({
      urls: server.urls.filter((url) => typeof url === "string"),
      username: typeof server.username === "string" ? server.username : "",
      credential: typeof server.credential === "string" ? server.credential : "",
    }));
  }

  function addIceRow(server = { urls: [], username: "", credential: "" }) {
    if (iceRows.length >= 4) return;
    const id = `ice-row-${++iceRowSequence}`;
    const root = el("fieldset", "ice-server-row");
    const legend = el("legend", "", `Сервер ${iceRows.length + 1}`);
    const urlsLabel = el("label", "", "Адреса STUN / TURN"); urlsLabel.htmlFor = `${id}-urls`;
    const urls = document.createElement("textarea"); urls.id = `${id}-urls`; urls.rows = 2; urls.maxLength = 4096;
    urls.placeholder = "stun:узел:3478\nturn:узел:3478?transport=udp"; urls.spellcheck = false;
    urls.value = server.urls.join("\n");
    const userLabel = el("label", "", "Имя пользователя TURN"); userLabel.htmlFor = `${id}-user`;
    const username = document.createElement("input"); username.id = `${id}-user`; username.type = "text";
    username.autocomplete = "off"; username.maxLength = 256; username.spellcheck = false; username.value = server.username;
    const passwordLabel = el("label", "", "Пароль TURN"); passwordLabel.htmlFor = `${id}-password`;
    const credential = document.createElement("input"); credential.id = `${id}-password`; credential.type = "password";
    credential.autocomplete = "off"; credential.maxLength = 512; credential.value = server.credential;
    const actions = el("div", "ice-row-actions");
    const reveal = el("button", "quiet-button", "Показать пароль"); reveal.type = "button";
    reveal.addEventListener("click", () => { const show = credential.type === "password"; credential.type = show ? "text" : "password"; reveal.textContent = show ? "Скрыть пароль" : "Показать пароль"; });
    const remove = el("button", "quiet-button", "Удалить"); remove.type = "button";
    const row = { root, urls, username, credential, reveal, remove };
    remove.addEventListener("click", () => {
      if (call) return;
      const index = iceRows.indexOf(row); if (index >= 0) iceRows.splice(index, 1);
      root.remove(); iceDraftDirty = true; renderIceSettings();
    });
    for (const input of [urls, username, credential]) input.addEventListener("input", () => { iceDraftDirty = true; ui["ice-status"].textContent = "Есть несохранённые изменения."; });
    actions.append(reveal, remove); root.append(legend, urlsLabel, urls, userLabel, username, passwordLabel, credential, actions);
    iceRows.push(row); ui["ice-server-list"].append(root);
  }

  function renderIceSettings() {
    const servers = normalizedIceServers();
    const signature = JSON.stringify({ servers, relay_only: Boolean(view?.relay_only) });
    if (!iceDraftDirty && signature !== appliedIceSignature) {
      iceRows.splice(0); ui["ice-server-list"].replaceChildren();
      for (const server of servers) addIceRow(server);
      ui["relay-only"].checked = Boolean(view?.relay_only);
      appliedIceSignature = signature;
    }
    const p2p = configuredMediaRoute() === "p2p";
    const disabled = Boolean(call) || !attached || p2p;
    for (const row of iceRows) for (const field of [row.urls, row.username, row.credential, row.reveal, row.remove]) field.disabled = disabled;
    ui["ice-add"].disabled = disabled || iceRows.length >= 4;
    ui["ice-save"].disabled = disabled;
    ui["relay-only"].disabled = disabled;
    ui["ice-status"].textContent = p2p ? "В маршруте «Через сеть Volna» эти параметры не используются. Пакеты идут через P2P связи участников."
      : iceDraftDirty ? "Есть несохранённые изменения. Они применятся после сохранения и нового подключения."
      : "Встроенных ICE сервисов нет. Данные доступа находятся в памяти до выхода из Volna.";
    if (!routeDraftDirty) ui["media-route-select"].value = configuredMediaRoute();
    ui["media-route-select"].disabled = Boolean(call) || !attached;
    ui["route-save"].disabled = Boolean(call) || !attached || !routeDraftDirty;
    const chosen = ui["media-route-select"].value;
    ui["route-description"].textContent = chosen === "p2p"
      ? "Помогает при сложном NAT. Зашифрованные пакеты проходят через связи участников Volna; прямая P2P связь предпочтительна."
      : "Прямой WebRTC путь. При сложном NAT можно вернуться к маршруту через сеть Volna.";
  }

  async function saveMediaRoute(route) {
    if (!attached || call) throw new Error("Для смены маршрута сначала выйдите из звонка.");
    if (!["direct", "p2p"].includes(route)) throw new Error("Выберите известный маршрут медиа.");
    await command({ op: "media_route", route });
    routeDraftDirty = false;
    await refreshState();
    return testSnapshot();
  }

  async function rejoinViaVolna() {
    if (!call || routeSwitchBusy) return;
    const destination = { room: call.room, channel: call.channel };
    routeSwitchBusy = true; ui["fallback-p2p"].disabled = true;
    try {
      await leaveCall();
      await saveMediaRoute("p2p");
      await joinCall(destination.room, destination.channel, { captureAudio: false });
      notice("Вы в комнате через сеть Volna. Устройства остановлены; включите микрофон, камеру и экран нужными кнопками.");
    } finally { routeSwitchBusy = false; ui["fallback-p2p"].disabled = false; }
  }

  function createPeer(participant) {
    if (!call || peers.size >= MAX_REMOTE_PEERS) return null;
    const mediaRoute = configuredMediaRoute();
    const pc = new RTCPeerConnection({
      iceServers: mediaRoute === "p2p" ? [] : normalizedIceServers(),
      iceTransportPolicy: mediaRoute === "p2p" ? "all" : view?.relay_only ? "relay" : "all",
      bundlePolicy: "max-bundle", rtcpMuxPolicy: "require",
    });
    const entry = {
      peer: participant.peer, session: participant.session, participant, mediaRoute,
      pc, polite: view.peer > participant.peer, initialOfferer: view.peer < participant.peer,
      generation, localSession: call.session, transceivers: {}, makingOffer: false, ignoreOffer: false,
      settingRemoteAnswer: false, ignoredUfrags: new Set(), acceptedUfrags: new Set(), retiredUfrags: new Set(), candidates: [],
      negotiation: { offersSent: 0, offersReceived: 0, collisions: 0, ignoredOffers: 0, iceRestarts: 0, candidatesAdded: 0 },
      chain: Promise.resolve(), reconnectTimer: null, reconnectAttempts: 0,
      card: createPersonCard(false), screenCard: createScreenCard(false),
      audio: document.createElement("audio"), remoteTracks: {},
      statistics: {}, previousStat: null,
    };
    entry.audio.autoplay = true;
    entry.audio.muted = controls.deafened;
    entry.audio.hidden = true;
    entry.card.root.append(entry.audio);
    entry.card.name.textContent = participant.name || shortPeer(participant.peer);
    entry.screenCard.name.textContent = `${participant.name || shortPeer(participant.peer)} · экран`;
    ui["people-grid"].append(entry.card.root);
    ui["screen-grid"].append(entry.screenCard.root);
    peers.set(entry.peer, entry);
    pc.onnegotiationneeded = () => enqueue(entry, () => negotiate(entry));
    pc.onicecandidate = ({ candidate }) => {
      if (candidate && isCurrent(entry)) void sendSignal(entry, { candidate: candidate.toJSON() }).catch((error) => {
        if (isCurrent(entry)) notice(`Сигнализация: ${errorText(error)}`, true);
      });
    };
    pc.ontrack = (event) => attachRemoteTrack(entry, event);
    pc.onconnectionstatechange = () => {
      renderPeer(entry);
      if (pc.connectionState === "connected") {
        entry.reconnectAttempts = 0;
        clearTimeout(entry.reconnectTimer); entry.reconnectTimer = null;
      } else if (["failed", "disconnected"].includes(pc.connectionState)) scheduleReconnect(entry);
    };
    pc.oniceconnectionstatechange = () => {
      renderPeer(entry);
      if (["failed", "disconnected"].includes(pc.iceConnectionState)) scheduleReconnect(entry);
    };
    if (entry.initialOfferer) {
      entry.transceivers.audio = pc.addTransceiver("audio", { direction: "sendrecv" });
      entry.transceivers.camera = pc.addTransceiver("video", { direction: "sendrecv" });
      entry.transceivers.screen = pc.addTransceiver("video", { direction: "sendrecv" });
      preferOpus(entry.transceivers.audio);
      for (const source of SOURCE_ORDER) void replaceSource(entry, source);
    }
    renderPeer(entry);
    return entry;
  }

  function preferOpus(transceiver) {
    if (typeof transceiver?.setCodecPreferences !== "function") return;
    const codecs = RTCRtpReceiver.getCapabilities?.("audio")?.codecs;
    if (!codecs) return;
    const opus = codecs.filter((codec) => codec.mimeType.toLowerCase() === "audio/opus");
    if (!opus.length) return;
    try { transceiver.setCodecPreferences([...opus, ...codecs.filter((codec) => codec.mimeType.toLowerCase() !== "audio/opus")]); } catch { /* Browser default already prefers Opus. */ }
  }

  function isCurrent(entry) {
    return Boolean(call && call.session === entry.localSession && attached && generation === entry.generation && peers.get(entry.peer) === entry && entry.pc.signalingState !== "closed");
  }

  function enqueue(entry, action) {
    entry.chain = entry.chain.then(async () => { if (isCurrent(entry)) await action(); }).catch((error) => {
      if (isCurrent(entry)) notice(`Соединение с ${entry.participant.name || shortPeer(entry.peer)}: ${errorText(error)}`, true);
    });
    return entry.chain;
  }

  function sendSignal(entry, data) {
    if (!isCurrent(entry)) return Promise.resolve();
    return command({ op: "signal", to: entry.peer, source_session: entry.localSession, target_session: entry.session, data });
  }

  async function negotiate(entry) {
    if (!isCurrent(entry) || !entry.transceivers.audio || entry.pc.signalingState !== "stable") return;
    try {
      entry.makingOffer = true;
      await entry.pc.setLocalDescription();
      if (!isCurrent(entry)) return;
      if (entry.pc.localDescription.type === "offer") entry.negotiation.offersSent += 1;
      await sendSignal(entry, { description: entry.pc.localDescription.toJSON() });
    } finally { entry.makingOffer = false; }
  }

  function remoteUfrags(sdp) {
    return new Set([...sdp.matchAll(/^a=ice-ufrag:([^\r\n]+)/gm)].map((match) => match[1]));
  }

  function validDescription(description) {
    if (!description || !["offer", "answer"].includes(description.type) || typeof description.sdp !== "string" || description.sdp.length > 131072) return false;
    const kinds = [...description.sdp.matchAll(/^m=([^ ]+) /gm)].map((match) => match[1]);
    return kinds.length === 3 && kinds[0] === "audio" && kinds[1] === "video" && kinds[2] === "video";
  }

  async function receiveSignal(event) {
    if (!call || event.target_session !== call.session || typeof event.from !== "string" || typeof event.session !== "string") return;
    let participant = participantViews.get(event.from);
    if (!participant || participant.session !== event.session) {
      await refreshState();
      participant = participantViews.get(event.from);
    }
    if (!call || event.target_session !== call.session || !participant || participant.session !== event.session) return;
    const entry = peers.get(event.from) || createPeer(participant);
    if (!entry || entry.session !== event.session) return;
    await enqueue(entry, async () => {
      const description = event.data?.description;
      const candidate = event.data?.candidate;
      if (description) {
        if (!validDescription(description)) throw new Error("Получен неподдерживаемый SDP контракт.");
        if (description.type === "offer") entry.negotiation.offersReceived += 1;
        const readyForOffer = !entry.makingOffer && (entry.pc.signalingState === "stable" || entry.settingRemoteAnswer);
        const collision = description.type === "offer" && !readyForOffer;
        if (collision) entry.negotiation.collisions += 1;
        entry.ignoreOffer = !entry.polite && collision;
        if (entry.ignoreOffer) {
          entry.negotiation.ignoredOffers += 1;
          for (const ufrag of remoteUfrags(description.sdp)) entry.ignoredUfrags.add(ufrag);
          if (entry.ignoredUfrags.size > 16) entry.ignoredUfrags.clear();
          return;
        }
        entry.settingRemoteAnswer = description.type === "answer";
        try { await entry.pc.setRemoteDescription(description); }
        finally { entry.settingRemoteAnswer = false; }
        const accepted = remoteUfrags(entry.pc.remoteDescription.sdp);
        for (const previous of entry.acceptedUfrags) {
          if (!accepted.has(previous)) entry.retiredUfrags.add(previous);
        }
        for (const ufrag of accepted) {
          // A polite rollback may use the ignored offer's credentials again in
          // its accepted answer. They are valid now, regardless of earlier glare.
          entry.ignoredUfrags.delete(ufrag);
          entry.retiredUfrags.delete(ufrag);
        }
        entry.acceptedUfrags = accepted;
        while (entry.retiredUfrags.size > 16) entry.retiredUfrags.delete(entry.retiredUfrags.values().next().value);
        bindTransceivers(entry);
        for (const source of SOURCE_ORDER) await replaceSource(entry, source);
        await flushCandidates(entry);
        if (description.type === "offer") {
          await entry.pc.setLocalDescription();
          await sendSignal(entry, { description: entry.pc.localDescription.toJSON() });
        }
      } else if (candidate && typeof candidate.candidate === "string" && candidate.candidate.length <= 2048) {
        const ufrag = candidateUfrag(candidate);
        if (ufrag && entry.retiredUfrags.has(ufrag)) return;
        if (entry.pc.remoteDescription && ufrag && entry.acceptedUfrags.has(ufrag)) {
          await addCandidate(entry, candidate);
        } else if (entry.pc.remoteDescription && !ufrag && !entry.ignoreOffer) {
          // Browsers normally supply usernameFragment; older implementations may
          // omit it. Preserve a not-yet-applicable candidate for the next SDP.
          if (!await addCandidate(entry, candidate)) queueCandidate(entry, candidate, null);
        } else queueCandidate(entry, candidate, ufrag);
      }
    });
  }

  function candidateUfrag(candidate) {
    if (typeof candidate.usernameFragment === "string" && candidate.usernameFragment.length > 0) return candidate.usernameFragment;
    return candidate.candidate.match(/(?:^|\s)ufrag\s+(\S+)/)?.[1] || null;
  }

  function queueCandidate(entry, candidate, ufrag) {
    const now = performance.now();
    entry.candidates = entry.candidates.filter((item) => now - item.queuedAt < 30_000 && (!item.ufrag || !entry.retiredUfrags.has(item.ufrag)));
    if (entry.candidates.some((item) => item.candidate.candidate === candidate.candidate && item.candidate.sdpMid === candidate.sdpMid && item.ufrag === ufrag)) return;
    if (entry.candidates.length >= 128) entry.candidates.shift();
    // Unknown and glare credentials can become the accepted generation later.
    // Keep them bounded instead of dropping candidates under ignoreOffer.
    entry.candidates.push({ candidate, ufrag, queuedAt: now });
  }

  async function flushCandidates(entry) {
    const pending = entry.candidates.splice(0);
    const now = performance.now();
    for (const item of pending) {
      if (!isCurrent(entry)) return;
      if (now - item.queuedAt >= 30_000 || (item.ufrag && entry.retiredUfrags.has(item.ufrag))) continue;
      if (item.ufrag && !entry.acceptedUfrags.has(item.ufrag)) {
        entry.candidates.push(item);
        continue;
      }
      if (!await addCandidate(entry, item.candidate) && !item.ufrag) entry.candidates.push(item);
    }
  }

  async function addCandidate(entry, candidate) {
    if (!isCurrent(entry) || !entry.pc.remoteDescription) return false;
    const ufrag = candidateUfrag(candidate);
    if (ufrag && !entry.acceptedUfrags.has(ufrag)) return false;
    try {
      await entry.pc.addIceCandidate(candidate);
      entry.negotiation.candidatesAdded += 1;
      return true;
    } catch { return false; } // A single invalid/stale candidate cannot abort others.
  }

  function bindTransceivers(entry) {
    const all = entry.pc.getTransceivers().filter((transceiver) => !transceiver.stopped);
    if (all.length !== 3 || all[0].receiver.track.kind !== "audio" || all[1].receiver.track.kind !== "video" || all[2].receiver.track.kind !== "video") {
      throw new Error("Пир изменил порядок медиаканалов. Требуется переподключение.");
    }
    for (let index = 0; index < SOURCE_ORDER.length; index += 1) {
      // SRD-created answerer transceivers start recvonly. replaceTrack alone
      // does not negotiate outbound media; reserve both directions explicitly.
      all[index].direction = "sendrecv";
      entry.transceivers[SOURCE_ORDER[index]] = all[index];
    }
    preferOpus(entry.transceivers.audio);
  }

  async function replaceSource(entry, source) {
    const transceiver = entry.transceivers[source];
    if (!transceiver || !isCurrent(entry)) return;
    await transceiver.sender.replaceTrack(local[source]?.track || null);
    if (local[source]) {
      const params = transceiver.sender.getParameters();
      if (params.encodings?.length) {
        const p2p = entry.mediaRoute === "p2p" || entry.statistics.route === "p2p";
        params.encodings[0].maxBitrate = source === "audio" ? 64_000 : source === "camera" ? (p2p ? 700_000 : 1_800_000)
          : p2p ? (currentQuality().height === 1080 ? 2_500_000 : 1_500_000) : currentQuality().bitrate;
        if (source !== "audio") params.encodings[0].maxFramerate = source === "screen" ? currentQuality().fps : 30;
        try { await transceiver.sender.setParameters(params); } catch { /* Negotiated envelope remains browser-controlled. */ }
      }
    }
  }

  function attachRemoteTrack(entry, event) {
    if (!isCurrent(entry)) { event.track.stop(); return; }
    const all = entry.pc.getTransceivers();
    const index = all.indexOf(event.transceiver);
    const source = SOURCE_ORDER[index];
    if (!source || (source === "audio") !== (event.track.kind === "audio")) { event.track.stop(); return; }
    entry.remoteTracks[source] = event.track;
    const element = source === "audio" ? entry.audio : source === "camera" ? entry.card.video : entry.screenCard.video;
    element.srcObject = new MediaStream([event.track]);
    if (source === "audio") {
      element.muted = controls.deafened;
      void setAudioSink(element);
      void element.play().catch(() => { if (isCurrent(entry)) ui["enable-audio"].hidden = false; });
    } else {
      element.muted = true;
      void element.play().catch(() => {});
    }
    event.track.onunmute = () => renderPeer(entry);
    event.track.onmute = () => renderPeer(entry);
    event.track.onended = () => renderPeer(entry);
    renderPeer(entry);
  }

  async function setAudioSink(element) {
    if (typeof element.setSinkId !== "function") return;
    try { await element.setSinkId(ui["speaker-select"].value || ""); }
    catch (error) { notice(`Не удалось выбрать вывод звука: ${errorText(error)}`); }
  }

  function scheduleReconnect(entry) {
    if (!isCurrent(entry) || entry.reconnectTimer || entry.reconnectAttempts >= 5) return;
    const delay = Math.min(20_000, 1500 * 2 ** entry.reconnectAttempts);
    entry.reconnectTimer = setTimeout(() => {
      entry.reconnectTimer = null;
      if (!isCurrent(entry) || entry.pc.connectionState === "connected") return;
      entry.reconnectAttempts += 1;
      enqueue(entry, async () => {
        if (entry.pc.signalingState !== "stable") { scheduleReconnect(entry); return; }
        // Existing tracks are reused. Reconnect never starts any capture API.
        entry.negotiation.iceRestarts += 1;
        entry.pc.restartIce();
      });
      scheduleReconnect(entry);
    }, delay);
  }

  function closePeer(entry) {
    clearTimeout(entry.reconnectTimer);
    entry.pc.onnegotiationneeded = null;
    entry.pc.onicecandidate = null;
    entry.pc.ontrack = null;
    entry.pc.onconnectionstatechange = null;
    entry.pc.oniceconnectionstatechange = null;
    entry.pc.close();
    for (const track of Object.values(entry.remoteTracks)) track.stop();
    entry.audio.srcObject = null; entry.card.video.srcObject = null; entry.screenCard.video.srcObject = null;
    entry.card.root.remove(); entry.screenCard.root.remove();
  }

  function reconcilePeers() {
    if (!call || !view || !attached) return;
    const participants = (Array.isArray(view.participants) ? view.participants : [])
      .filter((participant) => typeof participant.peer === "string" && typeof participant.session === "string" && participant.peer !== view.peer)
      .sort((a, b) => a.peer.localeCompare(b.peer)).slice(0, MAX_REMOTE_PEERS);
    participantViews.clear();
    for (const participant of participants) participantViews.set(participant.peer, participant);
    for (const [peer, entry] of peers) {
      const participant = participantViews.get(peer);
      if (!participant || participant.session !== entry.session) { closePeer(entry); peers.delete(peer); }
    }
    for (const participant of participants) {
      const entry = peers.get(participant.peer) || createPeer(participant);
      if (entry) { entry.participant = participant; renderPeer(entry); }
    }
  }

  function shortPeer(peer) { return String(peer || "").slice(-8); }
  function initials(name) { return [...String(name || "?").trim()].slice(0, 2).join("").toLocaleUpperCase(); }
  function el(tag, className, text) {
    const node = document.createElement(tag);
    if (className) node.className = className;
    if (text !== undefined) node.textContent = text;
    return node;
  }

  function createPersonCard(isLocal) {
    const root = el("article", `person-card${isLocal ? " local" : ""}`);
    const avatar = el("div", "avatar");
    const video = document.createElement("video");
    video.autoplay = true; video.playsInline = true; video.muted = true;
    if (isLocal) video.className = "local-camera";
    const connection = el("span", "connection-pill");
    const bottom = el("div", "card-bottom");
    const identity = el("div", "identity");
    const name = el("div", "name");
    const source = el("small", "source-label");
    const flags = el("div", "flags");
    const speech = el("span", "speech-indicator", "Говорит"); speech.hidden = true;
    identity.append(name, source); bottom.append(identity, flags);
    root.append(avatar, video, connection, speech, bottom);
    return { root, avatar, video, connection, speech, name, source, flags };
  }

  function createScreenCard(isLocal) {
    const root = el("article", "screen-card");
    const placeholder = el("div", "screen-placeholder", "Ожидаем видеопоток…");
    const video = document.createElement("video");
    video.autoplay = true; video.playsInline = true; video.muted = true;
    const caption = el("div", "screen-caption");
    const name = el("span"); const info = el("small", "", isLocal ? "Ваш источник" : "Зашифрованный медиапоток");
    caption.append(name, info); root.append(placeholder, video, caption);
    root.hidden = true;
    return { root, placeholder, video, name, info };
  }

  function renderFlags(container, values) {
    container.replaceChildren(...values.map(([text, off]) => el("span", `flag${off ? " off" : ""}`, text)));
  }

  function renderPeer(entry) {
    if (!isCurrent(entry)) return;
    const participant = entry.participant;
    const name = participant.name || shortPeer(entry.peer);
    entry.card.name.textContent = name;
    entry.card.avatar.textContent = initials(name);
    const cameraTrack = entry.remoteTracks.camera;
    entry.card.video.hidden = !participant.camera || !cameraTrack || cameraTrack.readyState !== "live" || cameraTrack.muted;
    entry.card.root.classList.toggle("has-camera", !entry.card.video.hidden);
    const speaking = participant.mic && entry.pc.connectionState === "connected" && entry.statistics.audioLevel > 0.025;
    entry.card.root.classList.toggle("is-speaking", Boolean(speaking));
    entry.card.speech.hidden = !speaking;
    const state = entry.pc.connectionState;
    const route = entry.statistics.route;
    const routeLabel = route === "p2p" ? "Через сеть Volna" : route === "relay" ? "Через TURN" : route === "direct" ? "Напрямую" : "Маршрут уточняется";
    const labels = { new: "Ожидаем участника", connecting: "Соединяемся…", connected: routeLabel, disconnected: "Восстанавливаем связь…", failed: "Нужен другой путь", closed: "Соединение закрыто" };
    entry.card.connection.textContent = labels[state] || state;
    entry.card.connection.className = `connection-pill${state === "connected" ? route === "relay" ? " relayed" : " connected" : ["failed", "disconnected"].includes(state) ? " failed" : ""}`;
    entry.card.source.textContent = participant.camera ? entry.card.video.hidden ? "Подключаем камеру…" : "Камера" : "Камера выключена";
    renderFlags(entry.card.flags, [[participant.mic ? "Микр." : "Без микр.", !participant.mic], ...(participant.deafened ? [["Без звука", true]] : []), ...(participant.screen ? [["Экран", false]] : [])]);
    entry.screenCard.root.hidden = !participant.screen;
    entry.screenCard.name.textContent = `${name} · экран`;
    entry.screenCard.info.textContent = state === "connected" ? routeLabel : "Подключение…";
    const screenTrack = entry.remoteTracks.screen;
    const screenReady = screenTrack?.readyState === "live" && !screenTrack.muted;
    entry.screenCard.video.hidden = !screenReady;
    entry.screenCard.placeholder.hidden = Boolean(screenReady);
    ui["screen-section"].hidden = !local.screen && ![...participantViews.values()].some((p) => p.screen);
    const connected = [...peers.values()].filter((p) => p.pc.connectionState === "connected").length;
    ui["mesh-label"].textContent = `${connected} из ${peers.size} соединений · маршрут указан на карточках`;
    ui["route-help"].hidden = !call || configuredMediaRoute() === "p2p" || ![...peers.values()].some((peer) => peer.pc.connectionState === "failed" || (peer.pc.connectionState === "disconnected" && peer.reconnectAttempts >= 2));
    applyCallLayout();
  }

  function renderLocal() {
    if (!call) return;
    if (!localCard) { localCard = createPersonCard(true); ui["people-grid"].prepend(localCard.root); }
    const name = view?.name || "Вы";
    localCard.name.textContent = `${name} (вы)`;
    localCard.avatar.textContent = initials(name);
    localCard.connection.textContent = syntheticMode ? "Синтетический тест" : "Это устройство";
    localCard.source.textContent = local.camera ? "Камера" : "Камера выключена";
    localCard.video.hidden = !local.camera;
    localCard.root.classList.toggle("has-camera", Boolean(local.camera));
    localCard.root.classList.toggle("is-speaking", Boolean(controls.mic && localSpeaking));
    localCard.speech.hidden = !(controls.mic && localSpeaking);
    const cameraStream = local.camera?.stream || null;
    if (localCard.video.srcObject !== cameraStream) {
      localCard.video.srcObject = cameraStream;
      if (cameraStream) void localCard.video.play().catch(() => {});
    }
    renderFlags(localCard.flags, [[controls.mic ? "Микр." : "Без микр.", !controls.mic], ...(controls.deafened ? [["Без звука", true]] : []), ...(local.screen ? [["Экран", false]] : [])]);
    if (local.screen) {
      if (!localScreenCard) { localScreenCard = createScreenCard(true); ui["screen-grid"].prepend(localScreenCard.root); }
      localScreenCard.name.textContent = `${name} · ваш экран`;
      localScreenCard.root.hidden = false;
      localScreenCard.placeholder.hidden = true;
      if (localScreenCard.video.srcObject !== local.screen.stream) {
        localScreenCard.video.srcObject = local.screen.stream;
        void localScreenCard.video.play().catch(() => {});
      }
      updateQualityInfo();
    } else if (localScreenCard) { localScreenCard.root.remove(); localScreenCard = null; }
    applyCallLayout();
  }

  // This changes presentation only. Active screen capture is always visible.
  function applyCallLayout() {
    const sharing = Boolean(call && (local.screen || [...participantViews.values()].some(p => p.screen)));
    const cameras = Boolean(local.camera || [...participantViews.values()].some(p => p.camera));
    const layout = sharing ? "share" : callLayout === "auto" ? cameras ? "video" : "voice" : callLayout;
    $("call-workspace").dataset.layout = layout;
    $("people-grid").dataset.count = String(call ? peers.size + 1 : 0);
    $("room-intro").hidden = !call;
    $("room-headline").textContent = sharing ? "Показывайте. Обсуждайте. Оставайтесь рядом." : layout === "voice" ? "Можно просто быть рядом." : "Лица на одной волне.";
    $("room-subline").textContent = sharing ? "Демонстрация и участники остаются на одном экране." : layout === "voice" ? "Знакомые голоса, понятные состояния, свой круг." : "Каждый в кадре. Разговор — в центре внимания.";
    document.querySelectorAll("[data-call-layout]").forEach(button => {
      button.setAttribute("aria-pressed", String(button.dataset.callLayout === (sharing ? "auto" : callLayout)));
      button.disabled = sharing && button.dataset.callLayout !== "auto";
    });
  }

  function selectOptions(select, options, selected, emptyLabel) {
    const signature = options.map((option) => `${option.value}\u0000${option.text}`).join("\u0001");
    if (select.dataset.options !== signature) {
      select.replaceChildren(...(options.length ? options : [{ value: "", text: emptyLabel }]).map((option) => new Option(option.text, option.value)));
      select.dataset.options = signature;
    }
    if (options.some((option) => option.value === selected)) select.value = selected;
    else if (options.length) select.value = options[0].value;
  }

  // Keep the decorative SVG in control buttons while updating their real state.
  function setButtonLabel(id, text) {
    const button = ui[id];
    const label = button.querySelector("[data-button-label]");
    if (label) label.textContent = text;
    else button.textContent = text;
    button.title = text;
    button.setAttribute("aria-label", text);
  }

  // Only the validated local state chooses presentation. Never interpret theme as HTML/CSS.
  function applyPanelTheme() {
    const theme = view?.theme === "daylight" ? "daylight" : "signal";
    if (document.documentElement.dataset.theme !== theme) document.documentElement.dataset.theme = theme;
  }

  function render() {
    applyPanelTheme();
    const rooms = Array.isArray(view?.rooms) ? view.rooms : [];
    selectOptions(ui["room-select"], rooms.map((room) => ({ value: room.id, text: room.name })), selectedRoom, "Нет сообществ");
    selectedRoom = ui["room-select"].value;
    const room = rooms.find((item) => item.id === selectedRoom);
    $("rail-room-name").textContent = initials(room?.name || "Volna");
    $("rail-room-name").title = room?.name || "Выберите сообщество";
    $("rail-profile-name").textContent = initials(view?.name || "Я");
    const channels = Array.isArray(room?.channels) ? room.channels : [];
    selectOptions(ui["channel-select"], channels.map((channel) => ({ value: channel.id, text: channel.name })), selectedChannel, "Нет голосовых каналов");
    selectedChannel = ui["channel-select"].value;
    ui["room-select"].disabled = Boolean(call || joining);
    ui["channel-select"].disabled = Boolean(call || joining);
    ui["join-button"].disabled = !attached || !panelReady || joining || Boolean(call) || !selectedChannel;
    setButtonLabel("join-button", joining ? "Подключаемся…" : call ? "Вы в комнате" : embeddedMode ? "Войти" : "Подключиться к комнате");
    const activeRoom = rooms.find((item) => item.id === call?.room);
    const activeChannel = activeRoom?.channels?.find((item) => item.id === call?.channel);
    ui["call-title"].textContent = call ? activeChannel?.name || "Голосовой канал" : "Соберите своих людей";
    ui["peer-count"].textContent = `${call ? peers.size + 1 : 0} участников · до 8`;
    ui["route-badge"].textContent = configuredMediaRoute() === "p2p" ? "Через сеть Volna" : "Прямой режим";
    if (!call) ui["route-help"].hidden = true;
    ui["empty-state"].hidden = Boolean(call);
    ui["people-section"].hidden = !call;
    if (call && peers.size === 0) ui["mesh-label"].textContent = "Ждём участников. Вы уже в комнате.";
    ui["screen-section"].hidden = !call || (!local.screen && ![...participantViews.values()].some((p) => p.screen));
    for (const id of ["mic-button", "deafen-button", "camera-button", "screen-button", "leave-button"]) ui[id].disabled = !call || !attached;
    ui["camera-button"].disabled ||= mediaBusy;
    ui["screen-button"].disabled ||= screenPending;
    setButtonLabel("mic-button", controls.mic ? "Микрофон вкл" : "Микрофон выкл");
    ui["mic-button"].classList.toggle("off", Boolean(call && !controls.mic));
    ui["mic-button"].setAttribute("aria-pressed", String(controls.mic));
    setButtonLabel("deafen-button", controls.deafened ? "Звук выкл" : "Звук вкл");
    ui["deafen-button"].setAttribute("aria-pressed", String(!controls.deafened && Boolean(call)));
    ui["deafen-button"].classList.toggle("off", Boolean(call && controls.deafened));
    setButtonLabel("camera-button", local.camera ? "Выключить камеру" : "Камера");
    ui["camera-button"].setAttribute("aria-pressed", String(Boolean(local.camera)));
    setButtonLabel("screen-button", screenPending ? "Выберите источник…" : local.screen ? "Остановить экран" : "Экран");
    ui["screen-button"].setAttribute("aria-pressed", String(Boolean(local.screen)));
    const capturing = SOURCE_ORDER.some((source) => local[source]);
    ui["capture-dot"].className = `status-dot${capturing ? " good" : ""}`;
    ui["capture-title"].textContent = call ? "Вы в комнате" : "Вы вне звонка";
    ui["capture-description"].textContent = capturing ? [local.audio ? (controls.mic ? "Микрофон" : "Микрофон выключен") : "", local.camera ? "камера" : "", local.screen ? "экран" : ""].filter(Boolean).join(" · ") : "Устройства не захватываются";
    renderIceSettings();
    ui["call-status"].textContent = call ? (view?.status || "Пакеты защищены WebRTC. Фактический маршрут виден на карточках участников.") : "Устройства выключены. Выберите канал и подключитесь, когда будете готовы.";
    renderLocal();
    applyCallLayout();
  }

  function updateQualityInfo() {
    const track = local.screen?.track;
    if (!track) {
      ui["quality-info"].textContent = "Фактический размер зависит от выбранного источника и браузера.";
      return;
    }
    const settings = track.getSettings();
    const text = `${settings.width || "?"} × ${settings.height || "?"} · ${Number(settings.frameRate || 0).toFixed(0)} кадров/с`;
    ui["quality-info"].textContent = `Фактический захват: ${text}`;
    if (localScreenCard) localScreenCard.info.textContent = text;
  }

  async function collectPeerStats(entry) {
    if (!isCurrent(entry)) return entry.statistics;
    const report = await entry.pc.getStats();
    if (!isCurrent(entry)) return entry.statistics;
    const result = {
      peer: entry.peer, session: entry.session, connectionState: entry.pc.connectionState,
      signalingState: entry.pc.signalingState,
      iceConnectionState: entry.pc.iceConnectionState, inboundAudioPackets: 0, inboundVideoPackets: 0,
      inboundAudioBytes: 0, inboundVideoBytes: 0, outboundAudioPackets: 0, outboundVideoPackets: 0,
      outboundAudioBytes: 0, outboundVideoBytes: 0, packetsLost: 0, framesDecoded: 0,
      rttMs: null, jitterMs: null, candidateType: null, audioCodec: null,
      route: null, selectedPair: null, audioLevel: null, localAudioLevel: null,
      pcConfiguration: { iceServersCount: entry.pc.getConfiguration().iceServers.length, iceTransportPolicy: entry.pc.getConfiguration().iceTransportPolicy },
      negotiation: { ...entry.negotiation, queuedCandidates: entry.candidates.length },
      transceiverDirections: SOURCE_ORDER.map((source) => ({ source, mid: entry.transceivers[source]?.mid || null, direction: entry.transceivers[source]?.direction || null, currentDirection: entry.transceivers[source]?.currentDirection || null })),
      videos: ["camera", "screen"].map((source) => {
        const video = source === "camera" ? entry.card.video : entry.screenCard.video;
        return { source, mid: entry.transceivers[source]?.mid || null, width: video.videoWidth, height: video.videoHeight, readyState: video.readyState, trackState: entry.remoteTracks[source]?.readyState || null };
      }),
    };
    let selectedPair;
    for (const item of report.values()) {
      if (item.type === "transport" && item.selectedCandidatePairId) selectedPair = report.get(item.selectedCandidatePairId);
      if (item.type === "candidate-pair" && item.state === "succeeded" && item.nominated && !selectedPair) selectedPair = item;
      const kind = item.kind || item.mediaType;
      if (item.type === "inbound-rtp" && !item.isRemote) {
        if (kind === "audio" && typeof item.audioLevel === "number" && Number.isFinite(item.audioLevel)) result.audioLevel = item.audioLevel;
        if (kind === "audio") { result.inboundAudioPackets += item.packetsReceived || 0; result.inboundAudioBytes += item.bytesReceived || 0; }
        if (kind === "video") { result.inboundVideoPackets += item.packetsReceived || 0; result.inboundVideoBytes += item.bytesReceived || 0; result.framesDecoded += item.framesDecoded || 0; }
        result.packetsLost += item.packetsLost || 0;
        if (kind === "audio" && typeof item.jitter === "number") result.jitterMs = item.jitter * 1000;
        if (kind === "audio" && item.codecId) result.audioCodec = report.get(item.codecId)?.mimeType || null;
      }
      if (item.type === "outbound-rtp" && !item.isRemote) {
        if (kind === "audio") { result.outboundAudioPackets += item.packetsSent || 0; result.outboundAudioBytes += item.bytesSent || 0; }
        if (kind === "video") { result.outboundVideoPackets += item.packetsSent || 0; result.outboundVideoBytes += item.bytesSent || 0; }
      }
      if (item.type === "media-source" && kind === "audio" && typeof item.audioLevel === "number" && Number.isFinite(item.audioLevel)) result.localAudioLevel = item.audioLevel;
    }
    if (selectedPair) {
      if (typeof selectedPair.currentRoundTripTime === "number") result.rttMs = selectedPair.currentRoundTripTime * 1000;
      const localCandidate = report.get(selectedPair.localCandidateId);
      const remoteCandidate = report.get(selectedPair.remoteCandidateId);
      result.candidateType = localCandidate?.candidateType || null;
      result.selectedPair = {
        remoteAddress: remoteCandidate?.address || remoteCandidate?.ip || null,
        remotePort: remoteCandidate?.port || null, remoteProtocol: remoteCandidate?.protocol || null,
        localCandidateType: localCandidate?.candidateType || null,
        remoteCandidateType: remoteCandidate?.candidateType || null,
      };
      const isLoopback = (candidate) => /^(?:127\.|::1$|::ffff:127\.)/i.test(candidate?.address || candidate?.ip || "");
      result.route = entry.mediaRoute === "p2p" || isLoopback(localCandidate) || isLoopback(remoteCandidate) ? "p2p"
        : localCandidate?.candidateType === "relay" || remoteCandidate?.candidateType === "relay" ? "relay" : "direct";
    }
    const now = performance.now();
    const total = result.inboundAudioBytes + result.inboundVideoBytes;
    result.receivingKbps = entry.previousStat && now > entry.previousStat.time ? Math.max(0, (total - entry.previousStat.bytes) * 8 / (now - entry.previousStat.time)) : null;
    entry.previousStat = { time: now, bytes: total };
    entry.statistics = result;
    if (result.localAudioLevel !== null) localSpeaking ||= result.localAudioLevel > 0.025;
    renderPeer(entry);
    return result;
  }

  async function updateStats() {
    localSpeaking = false;
    const entries = [...peers.values()];
    await Promise.all(entries.map(async (entry) => {
      try { await collectPeerStats(entry); } catch { /* A closed connection has no live stats. */ }
    }));
    const rows = [];
    let received = 0;
    for (const entry of peers.values()) {
      const stat = entry.statistics;
      received += (stat.inboundAudioBytes || 0) + (stat.inboundVideoBytes || 0);
      const row = el("div", "stat-row");
      const title = el("strong", "", entry.participant.name || shortPeer(entry.peer));
      const pieces = [entry.pc.connectionState];
      if (stat.rttMs !== null && stat.rttMs !== undefined) pieces.push(`RTT ${stat.rttMs.toFixed(0)} мс`);
      if (stat.jitterMs !== null && stat.jitterMs !== undefined) pieces.push(`jitter ${stat.jitterMs.toFixed(0)} мс`);
      if (stat.receivingKbps !== null && stat.receivingKbps !== undefined) pieces.push(`${stat.receivingKbps.toFixed(0)} кбит/с`);
      if (stat.candidateType) pieces.push(stat.candidateType);
      if (stat.route) pieces.push(stat.route === "p2p" ? "через сеть Volna" : stat.route === "relay" ? "через TURN" : "напрямую");
      if (stat.audioCodec) pieces.push(stat.audioCodec);
      pieces.push(`потери ${stat.packetsLost || 0}`);
      row.append(title, el("span", "", pieces.join(" · "))); rows.push(row);
    }
    ui["stats-list"].replaceChildren(...rows);
    ui["stats-summary"].textContent = peers.size ? `${peers.size} пиров · получено ${(received / 1024).toFixed(0)} КиБ RTP` : "Нет активных соединений";
    if (call) renderLocal();
  }

  function syntheticAudio() {
    if (!syntheticMode || !token || !attached || !call) throw new Error("Синтетические источники доступны только в авторизованном тестовом звонке.");
    const AudioContext = window.AudioContext || window.webkitAudioContext;
    const context = new AudioContext();
    const oscillator = context.createOscillator();
    oscillator.frequency.value = 440 + (view?.peer?.charCodeAt(0) || 0);
    const gain = context.createGain(); gain.gain.value = 0.035;
    const destination = context.createMediaStreamDestination();
    oscillator.connect(gain); gain.connect(destination); oscillator.start();
    void context.resume().catch(() => {});
    return { stream: destination.stream, cleanup: () => { try { oscillator.stop(); } catch {} void context.close().catch(() => {}); } };
  }

  function syntheticVideo(source) {
    if (!syntheticMode || !token || !attached || !call) throw new Error("Синтетические источники доступны только в авторизованном тестовом звонке.");
    const canvas = document.createElement("canvas");
    canvas.width = source === "screen" ? 960 : 640;
    canvas.height = source === "screen" ? 540 : 360;
    const context = canvas.getContext("2d");
    let frame = 0;
    const draw = () => {
      frame += 1;
      const w = canvas.width; const h = canvas.height;
      context.fillStyle = source === "screen" ? "#163e40" : "#443065"; context.fillRect(0, 0, w, h);
      context.fillStyle = source === "screen" ? "#9af0d7" : "#d8c6ff";
      context.font = `bold ${Math.round(w / 15)}px system-ui`;
      context.fillText(source === "screen" ? "SYNTHETIC SCREEN" : "SYNTHETIC CAMERA", w * .08, h * .35);
      context.font = `${Math.round(w / 30)}px system-ui`; context.fillText(shortPeer(view?.peer), w * .08, h * .5);
      context.fillRect((frame * 9) % w, h * .72, w * .12, h * .09);
      context.fillText(`frame ${frame}`, w * .08, h * .92);
    };
    draw();
    const stream = canvas.captureStream(15);
    const timer = setInterval(draw, 66);
    return { stream, cleanup: () => clearInterval(timer) };
  }

  async function startSynthetic(options = {}) {
    if (!syntheticMode || !attached || !call) throw new Error("Нет авторизованного тестового звонка.");
    const mine = generation;
    for (const source of SOURCE_ORDER) {
      if (!options[source] || local[source]) continue;
      const generated = source === "audio" ? syntheticAudio() : syntheticVideo(source);
      const request = ++sourceRequests[source];
      await installSource(source, generated.stream, generated.cleanup, mine, request);
    }
    return testSnapshot();
  }

  function testSnapshot() {
    return {
      call: call ? { ...call } : null, controls: { ...controls }, attached,
      media_route: configuredMediaRoute(), ice_serversCount: normalizedIceServers().length,
      localTracks: SOURCE_ORDER.flatMap((source) => local[source] ? local[source].stream.getTracks().map((track) => ({ source, kind: track.kind, readyState: track.readyState, enabled: track.enabled })) : []),
      lastStoppedTracks: lastStoppedTracks.map((track) => ({ ...track })),
      peers: [...peers.values()].map((entry) => ({ ...entry.statistics, peer: entry.peer, session: entry.session, connectionState: entry.pc.connectionState, signalingState: entry.pc.signalingState, iceConnectionState: entry.pc.iceConnectionState, pcConfiguration: { iceServersCount: entry.pc.getConfiguration().iceServers.length, iceTransportPolicy: entry.pc.getConfiguration().iceTransportPolicy }, negotiation: { ...entry.negotiation, queuedCandidates: entry.candidates.length }, transceiverDirections: SOURCE_ORDER.map((source) => ({ source, mid: entry.transceivers[source]?.mid || null, direction: entry.transceivers[source]?.direction || null, currentDirection: entry.transceivers[source]?.currentDirection || null })) })),
      errors: [...errors],
    };
  }

  ui["notice-close"].addEventListener("click", () => { ui.notice.hidden = true; });
  ui["takeover-button"].addEventListener("click", () => { void attach(true); });
  document.querySelectorAll("[data-call-layout]").forEach(button => button.addEventListener("click", () => {
    if (!["auto", "video", "voice"].includes(button.dataset.callLayout)) return;
    callLayout = button.dataset.callLayout; applyCallLayout();
  }));
  ui["room-select"].addEventListener("change", () => { selectedRoom = ui["room-select"].value; selectedChannel = ""; render(); });
  ui["channel-select"].addEventListener("change", () => { selectedChannel = ui["channel-select"].value; });
  ui["join-button"].addEventListener("click", () => {
    void joinCall(selectedRoom, selectedChannel, { captureAudio: !syntheticMode }).catch((error) => notice(errorText(error), true));
  });
  ui["leave-button"].addEventListener("click", () => { void leaveCall().catch((error) => notice(errorText(error), true)); });
  ui["mic-button"].addEventListener("click", () => { void setControls({ mic: !controls.mic }).catch((error) => notice(errorText(error), true)); });
  ui["deafen-button"].addEventListener("click", () => { void setControls({ deafened: !controls.deafened }).catch((error) => notice(errorText(error), true)); });
  ui["camera-button"].addEventListener("click", () => {
    if (mediaBusy) return;
    mediaBusy = true; render();
    void (local.camera ? stopCamera() : startCamera()).catch((error) => notice(errorText(error), true)).finally(() => { mediaBusy = false; render(); });
  });
  ui["screen-button"].addEventListener("click", clickScreen);
  ui["mic-select"].addEventListener("change", () => {
    if (call && local.audio && !syntheticMode) {
      void startMicrophone({ enabled: controls.mic }).catch((error) => notice(errorText(error), true));
    }
  });
  ui["camera-select"].addEventListener("change", () => {
    if (call && local.camera && !syntheticMode) void startCamera().catch((error) => notice(errorText(error), true));
  });
  ui["speaker-select"].addEventListener("change", () => { for (const entry of peers.values()) void setAudioSink(entry.audio); });
  ui["quality-select"].addEventListener("change", () => {
    if (!local.screen) return;
    const mine = generation;
    const track = local.screen.track;
    const quality = currentQuality();
    void local.screen.track.applyConstraints({ width: { ideal: quality.width }, height: { ideal: quality.height }, frameRate: { ideal: quality.fps, max: quality.fps } })
      .then(async () => {
        if (generation !== mine || local.screen?.track !== track) return;
        for (const entry of peers.values()) await replaceSource(entry, "screen");
        updateQualityInfo();
      })
      .catch((error) => notice(errorText(error), true));
  });
  ui["media-route-select"].addEventListener("change", () => { routeDraftDirty = true; renderIceSettings(); });
  ui["route-save"].addEventListener("click", () => { void saveMediaRoute(ui["media-route-select"].value).then(() => notice("Маршрут выбран. Теперь можно подключиться к комнате.")).catch((error) => notice(errorText(error), true)); });
  ui["fallback-p2p"].addEventListener("click", () => { void rejoinViaVolna().catch((error) => notice(errorText(error), true)); });
  ui["ice-add"].addEventListener("click", () => { if (!call) { addIceRow(); iceDraftDirty = true; renderIceSettings(); } });
  ui["relay-only"].addEventListener("change", () => { iceDraftDirty = true; renderIceSettings(); });
  ui["ice-save"].addEventListener("click", () => {
    if (call) { notice("Для изменения соединения сначала выйдите из звонка."); return; }
    const servers = iceRows.map((row) => ({ urls: row.urls.value.split(/\r?\n/).map((url) => url.trim()).filter(Boolean), username: row.username.value.trim(), credential: row.credential.value }));
    if (servers.some((server) => !server.urls.length)) { notice("Заполните адрес сервера или удалите пустую строку."); return; }
    const urlPattern = /^(?:stun|stuns|turn|turns):(?:\[[0-9a-f:.]+\]|[a-z0-9.-]+)(?::\d{1,5})?(?:\?transport=(?:udp|tcp))?$/i;
    if (servers.some((server) => server.urls.length > 4 || server.urls.some((url) => !urlPattern.test(url)))) { notice("Используйте STUN / TURN адреса без встроенного логина и пароля. Данные доступа вводятся в отдельные поля."); return; }
    if (ui["relay-only"].checked && !servers.some((server) => server.urls.some((url) => /^turns?:/i.test(url)))) { notice("Режим «Только TURN» требует хотя бы одного вашего TURN сервера."); return; }
    void command({ op: "ice_config", servers, relay_only: ui["relay-only"].checked }).then(async () => {
      iceDraftDirty = false; appliedIceSignature = ""; await refreshState();
      notice("Дополнительные ICE параметры применены для следующего прямого звонка. Данные доступа не сохраняются после выхода из Volna.");
    }).catch((error) => notice(errorText(error), true));
  });
  ui["enable-audio"].addEventListener("click", () => {
    void Promise.all([...peers.values()].map((entry) => entry.audio.play())).then(() => { ui["enable-audio"].hidden = true; }).catch((error) => notice(errorText(error)));
  });
  navigator.mediaDevices?.addEventListener?.("devicechange", () => { void enumerateDevices(); });
  window.addEventListener("pagehide", () => {
    const shouldLeave = attached && Boolean(call);
    stopLocalCall();
    if (shouldLeave) void api("/api/command", { op: "leave" }, { keepalive: true, noFatal: true }).catch(() => {});
    stopped = true; attached = false; panelReady = false; ++eventLoopId;
    clearTimeout(stateTimer); clearTimeout(heartbeatTimer); clearTimeout(statsTimer);
  });

  if (syntheticMode && token) {
    const testApi = {
      get ready() { return panelReady && attached && Boolean(view); },
      join: async (room, channel) => { await joinCall(room, channel, { captureAudio: false }); return testSnapshot(); },
      startSynthetic,
      mediaRoute: saveMediaRoute,
      configureNetwork: async (configuration = {}) => {
        if (!attached || call) throw new Error("Параметры меняются только вне звонка.");
        if (Array.isArray(configuration.ice_servers) || typeof configuration.relay_only === "boolean") {
          await command({ op: "ice_config", servers: Array.isArray(configuration.ice_servers) ? configuration.ice_servers : normalizedIceServers(), relay_only: Boolean(configuration.relay_only) });
          iceDraftDirty = false; appliedIceSignature = "";
        }
        if (configuration.media_route !== undefined) await saveMediaRoute(configuration.media_route);
        else await refreshState();
        return testSnapshot();
      },
      controls: async (next) => { await setControls(next); return testSnapshot(); },
      stopScreen: async () => { await stopScreen(); return testSnapshot(); },
      stopCamera: async () => { await stopCamera(); return testSnapshot(); },
      leave: async () => { await leaveCall(); return testSnapshot(); },
      stop: async () => { await leaveCall(); return testSnapshot(); },
      restartIce: async () => {
        if (!attached || !call) throw new Error("Нет авторизованного тестового звонка.");
        await Promise.all([...peers.values()].map((entry) => enqueue(entry, async () => {
          if (!isCurrent(entry)) return;
          entry.negotiation.iceRestarts += 1;
          entry.pc.restartIce();
          await negotiate(entry);
        })));
        return testSnapshot();
      },
      snapshot: testSnapshot,
      stats: async () => { await updateStats(); return testSnapshot(); },
    };
    Object.defineProperty(window, "volnaTest", { value: Object.freeze(testApi), writable: false, configurable: false });
  }
  render();
  void attach(false);
})();
