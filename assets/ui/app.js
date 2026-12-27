(() => {
  let state = null;
  let activeModalIndicator = null;
  let modalSelectedKeys = new Set();
  let capturingHotkeyIdx = null;
  let draftHotkey = null;
  let pendingBrowseTarget = null;
  let extraEmptyProgRow = {};
  let brightnessTimers = {};
  let cpState = null;
  let cpPreviewTimer = null;
  let cpPreviewRaf = null;
  let cpLastPreviewAt = 0;
  let cpLastPreviewHex = null;
  let cpPendingPreview = null;
  let fluentMenuTarget = null;
  let fluentMenuFocusIdx = -1;
  const CP_PREVIEW_INTERVAL_MS = 30;

  const COLOR_PRESETS = [
    "#FFFFFF", "#35A28C", "#00A3FF", "#3B82F6", "#A855F7",
    "#FF2D55", "#FF0B05", "#FF6E4B", "#FFD60A", "#2ECC71",
  ];

  // --- Color conversion helpers (HEX <-> RGB <-> HSV) ---
  function normalizeHex(raw) {
    if (!raw) return null;
    const s = raw.trim().replace(/^#/, "");
    if (!/^[0-9a-fA-F]{6}$/.test(s)) return null;
    return "#" + s.toUpperCase();
  }

  function hexToRgb(hex) {
    const clean = normalizeHex(hex) || "#FFFFFF";
    const n = parseInt(clean.slice(1), 16);
    return { r: (n >> 16) & 255, g: (n >> 8) & 255, b: n & 255 };
  }

  function rgbToHex(r, g, b) {
    const c = (x) => Math.max(0, Math.min(255, Math.round(x))).toString(16).padStart(2, "0");
    return ("#" + c(r) + c(g) + c(b)).toUpperCase();
  }

  function rgbToHsv(r, g, b) {
    r /= 255; g /= 255; b /= 255;
    const max = Math.max(r, g, b), min = Math.min(r, g, b);
    const d = max - min;
    let h = 0;
    if (d !== 0) {
      if (max === r) h = ((g - b) / d) % 6;
      else if (max === g) h = (b - r) / d + 2;
      else h = (r - g) / d + 4;
      h *= 60;
      if (h < 0) h += 360;
    }
    const s = max === 0 ? 0 : d / max;
    return { h, s, v: max };
  }

  function hsvToRgb(h, s, v) {
    h = ((h % 360) + 360) % 360;
    const c = v * s;
    const x = c * (1 - Math.abs(((h / 60) % 2) - 1));
    const m = v - c;
    let r = 0, g = 0, b = 0;
    if (h < 60) { r = c; g = x; }
    else if (h < 120) { r = x; g = c; }
    else if (h < 180) { g = c; b = x; }
    else if (h < 240) { g = x; b = c; }
    else if (h < 300) { r = x; b = c; }
    else { r = c; b = x; }
    return {
      r: Math.round((r + m) * 255),
      g: Math.round((g + m) * 255),
      b: Math.round((b + m) * 255),
    };
  }

  function clampInt(raw, min, max, fallback) {
    const n = parseInt(raw, 10);
    if (Number.isNaN(n)) return fallback;
    return Math.min(max, Math.max(min, n));
  }

  function isInteractingInside(containerId) {
    const root = document.getElementById(containerId);
    const active = document.activeElement;
    if (!root || !active || !root.contains(active)) return false;
    return active.tagName === "INPUT" || active.tagName === "TEXTAREA" || active.tagName === "SELECT";
  }

  function post(payload) {
    if (window.ipc && typeof window.ipc.postMessage === "function") {
      window.ipc.postMessage(JSON.stringify(payload));
    }
  }

  function t(key) {
    return (state && state.locale && state.locale[key]) || key;
  }

  function applyI18n() {
    document.querySelectorAll("[data-i18n]").forEach((el) => {
      const k = el.getAttribute("data-i18n");
      if (state && state.locale && state.locale[k]) {
        el.textContent = state.locale[k];
      }
    });
    const profInput = document.getElementById("inpProfileName");
    if (profInput) profInput.placeholder = t("profile_name_placeholder");
  }

  function applyThemeAndBackdrop() {
    if (!state) return;
    document.body.classList.toggle("light", !state.dark_effective);
    document.body.classList.toggle("dark", !!state.dark_effective);
    document.body.classList.remove("backdrop-acrylic", "backdrop-mica", "backdrop-normal");
    document.body.classList.add("backdrop-" + state.config.window_backdrop);
  }

  function renderStatus() {
    const st = state.status;
    document.getElementById("navDot").className = "dot " + st.state;

    const statusLabel = t("status_" + st.state);
    const trLabel = t("transport_" + st.transport_kind);
    const devName = st.driver_name || statusLabel;

    document.getElementById("navDeviceName").textContent = devName;

    const metaParts = [];
    if (st.last_error) {
      metaParts.push(st.last_error);
    } else if (st.driver_name) {
      metaParts.push(statusLabel);
    }
    if (st.transport_kind && st.transport_kind !== "none") {
      metaParts.push(trLabel);
    }
    if (st.battery_pct !== null && st.battery_pct !== undefined) {
      metaParts.push(st.charging ? `${st.battery_pct}% ⚡` : `${st.battery_pct}%`);
    }
    document.getElementById("navStatusMeta").textContent = metaParts.join(" · ") || statusLabel;
  }

  function renderNightTimeline(startH, endH) {
    const bar = document.getElementById("tlBar");
    const nowEl = document.getElementById("tlNow");
    if (!bar || !nowEl) return;
    bar.innerHTML = "";

    const s = clampInt(startH, 0, 23, 21);
    const e = clampInt(endH, 0, 23, 7);
    const addSeg = (fromH, toH) => {
      if (toH <= fromH) return;
      const seg = document.createElement("div");
      seg.className = "tl-night-seg";
      seg.style.left = ((fromH / 24) * 100).toFixed(3) + "%";
      seg.style.width = (((toH - fromH) / 24) * 100).toFixed(3) + "%";
      bar.appendChild(seg);
    };
    if (s < e) {
      addSeg(s, e);
    } else if (s > e) {
      addSeg(s, 24);
      addSeg(0, e);
    }

    const now = new Date();
    const mins = now.getHours() * 60 + now.getMinutes();
    const pct = (mins / 1440) * 100;
    nowEl.style.left = pct.toFixed(2) + "%";
    const hh = String(now.getHours()).padStart(2, "0");
    const mm = String(now.getMinutes()).padStart(2, "0");
    nowEl.title = `${hh}:${mm}`;
  }

  function renderNight() {
    const ns = document.getElementById("nightStart");
    const ne = document.getElementById("nightEnd");
    if (document.activeElement !== ns) ns.value = state.config.night_start;
    if (document.activeElement !== ne) ne.value = state.config.night_end;
    document.getElementById("dayNightBadge").textContent = state.is_night
      ? "☾ " + t("night")
      : "☀ " + t("day");
    renderNightTimeline(ns.value, ne.value);
  }

  // --- Custom Fluent Color Picker Popover ---
  const cpEl = document.getElementById("colorPicker");
  const cpSv = document.getElementById("cpSv");
  const cpSvThumb = document.getElementById("cpSvThumb");
  const cpHue = document.getElementById("cpHue");
  const cpHueThumb = document.getElementById("cpHueThumb");
  const cpPreviewDot = document.getElementById("cpPreviewDot");
  const cpHex = document.getElementById("cpHex");
  const cpR = document.getElementById("cpR");
  const cpG = document.getElementById("cpG");
  const cpB = document.getElementById("cpB");
  const cpPresets = document.getElementById("cpPresets");

  function dispatchColorPreviewNow(hex) {
    if (!cpState || !hex) return;
    if (hex === cpLastPreviewHex) return;
    cpLastPreviewHex = hex;
    cpLastPreviewAt = performance.now();
    cpState.onPreview(hex);
  }

  function flushColorPreview() {
    if (cpPreviewTimer) {
      clearTimeout(cpPreviewTimer);
      cpPreviewTimer = null;
    }
    if (cpPreviewRaf) {
      cancelAnimationFrame(cpPreviewRaf);
      cpPreviewRaf = null;
    }
    if (cpPendingPreview && cpState) {
      const hex = cpPendingPreview;
      cpPendingPreview = null;
      dispatchColorPreviewNow(hex);
    }
  }

  function emitColorPreview(hex) {
    if (!cpState) return;
    cpPendingPreview = hex;
    const elapsed = performance.now() - cpLastPreviewAt;
    if (elapsed >= CP_PREVIEW_INTERVAL_MS) {
      if (!cpPreviewRaf) {
        cpPreviewRaf = requestAnimationFrame(() => {
          cpPreviewRaf = null;
          flushColorPreview();
        });
      }
    } else if (!cpPreviewTimer) {
      cpPreviewTimer = setTimeout(() => {
        cpPreviewTimer = null;
        flushColorPreview();
      }, Math.max(4, Math.ceil(CP_PREVIEW_INTERVAL_MS - elapsed)));
    }
  }

  function syncColorPickerUI(skipField) {
    if (!cpState) return;
    const { h, s, v } = cpState;
    const rgb = hsvToRgb(h, s, v);
    const hex = rgbToHex(rgb.r, rgb.g, rgb.b);
    cpState.currentHex = hex;

    const pureHue = `hsl(${Math.round(h)}, 100%, 50%)`;
    cpSv.style.backgroundColor = pureHue;
    cpSvThumb.style.left = (s * 100).toFixed(2) + "%";
    cpSvThumb.style.top = ((1 - v) * 100).toFixed(2) + "%";
    cpSvThumb.style.backgroundColor = hex;

    cpHueThumb.style.left = ((h / 360) * 100).toFixed(2) + "%";
    cpHueThumb.style.backgroundColor = pureHue;
    cpPreviewDot.style.backgroundColor = hex;

    if (cpState.anchor) {
      cpState.anchor.style.backgroundColor = hex;
    }

    if (skipField !== "hex") {
      cpHex.value = hex;
      cpHex.classList.remove("invalid");
    }
    if (skipField !== "rgb") {
      cpR.value = rgb.r;
      cpG.value = rgb.g;
      cpB.value = rgb.b;
    }
  }

  function positionColorPicker(anchor) {
    const margin = 10;
    const rect = anchor.getBoundingClientRect();
    const pw = cpEl.offsetWidth || 274;
    const ph = cpEl.offsetHeight || 296;
    const vw = window.innerWidth;
    const vh = window.innerHeight;

    let left = rect.right - pw;
    if (left < margin) left = rect.left;
    if (left + pw > vw - margin) left = vw - pw - margin;
    if (left < margin) left = margin;

    let top = rect.bottom + 8;
    if (top + ph > vh - margin) {
      const above = rect.top - ph - 8;
      top = above >= margin ? above : Math.max(margin, vh - ph - margin);
    }
    cpEl.style.left = Math.round(left) + "px";
    cpEl.style.top = Math.round(top) + "px";
  }

  function openColorPicker(anchor, initialHex, onPreview, onCommit) {
    if (cpState && cpState.anchor === anchor) {
      commitColorPicker();
      return;
    }
    if (cpState) {
      commitColorPicker();
    }
    const clean = normalizeHex(initialHex) || "#FFFFFF";
    const rgb = hexToRgb(clean);
    const hsv = rgbToHsv(rgb.r, rgb.g, rgb.b);
    cpState = {
      anchor,
      initialHex: clean,
      currentHex: clean,
      h: hsv.h,
      s: hsv.s,
      v: hsv.v,
      onPreview,
      onCommit,
    };
    anchor.classList.add("open");
    cpEl.classList.remove("hidden");
    syncColorPickerUI(null);
    positionColorPicker(anchor);
  }

  function closeColorPickerDom() {
    if (cpPreviewTimer) {
      clearTimeout(cpPreviewTimer);
      cpPreviewTimer = null;
    }
    if (cpPreviewRaf) {
      cancelAnimationFrame(cpPreviewRaf);
      cpPreviewRaf = null;
    }
    cpPendingPreview = null;
    cpLastPreviewHex = null;
    if (cpState && cpState.anchor) {
      cpState.anchor.classList.remove("open");
    }
    cpEl.classList.add("hidden");
    cpState = null;
  }

  function commitColorPicker() {
    if (!cpState) return;
    const { currentHex, initialHex, onCommit } = cpState;
    closeColorPickerDom();
    if (currentHex !== initialHex) {
      onCommit(currentHex);
    }
    post({ cmd: "end_preview" });
  }

  function cancelColorPicker() {
    if (!cpState) return;
    const { anchor, initialHex } = cpState;
    if (anchor) anchor.style.backgroundColor = initialHex;
    closeColorPickerDom();
    post({ cmd: "end_preview" });
  }

  // Build preset circles once
  COLOR_PRESETS.forEach((hex) => {
    const btn = document.createElement("button");
    btn.type = "button";
    btn.className = "cp-preset";
    btn.style.backgroundColor = hex;
    btn.title = hex;
    btn.onclick = () => {
      if (!cpState) return;
      const rgb = hexToRgb(hex);
      const hsv = rgbToHsv(rgb.r, rgb.g, rgb.b);
      cpState.h = hsv.h;
      cpState.s = hsv.s;
      cpState.v = hsv.v;
      syncColorPickerUI(null);
      emitColorPreview(cpState.currentHex);
    };
    cpPresets.appendChild(btn);
  });

  // SV square drag
  function updateSvFromPointer(e) {
    if (!cpState) return;
    const r = cpSv.getBoundingClientRect();
    const s = Math.max(0, Math.min(1, (e.clientX - r.left) / r.width));
    const v = Math.max(0, Math.min(1, 1 - (e.clientY - r.top) / r.height));
    cpState.s = s;
    cpState.v = v;
    syncColorPickerUI(null);
    emitColorPreview(cpState.currentHex);
  }
  cpSv.addEventListener("pointerdown", (e) => {
    e.preventDefault();
    cpSv.setPointerCapture(e.pointerId);
    updateSvFromPointer(e);
  });
  cpSv.addEventListener("pointermove", (e) => {
    if (cpSv.hasPointerCapture(e.pointerId)) updateSvFromPointer(e);
  });
  cpSv.addEventListener("pointerup", flushColorPreview);
  cpSv.addEventListener("lostpointercapture", flushColorPreview);

  // Hue bar drag
  function updateHueFromPointer(e) {
    if (!cpState) return;
    const r = cpHue.getBoundingClientRect();
    const ratio = Math.max(0, Math.min(1, (e.clientX - r.left) / r.width));
    cpState.h = ratio * 360;
    syncColorPickerUI(null);
    emitColorPreview(cpState.currentHex);
  }
  cpHue.addEventListener("pointerdown", (e) => {
    e.preventDefault();
    cpHue.setPointerCapture(e.pointerId);
    updateHueFromPointer(e);
  });
  cpHue.addEventListener("pointermove", (e) => {
    if (cpHue.hasPointerCapture(e.pointerId)) updateHueFromPointer(e);
  });
  cpHue.addEventListener("pointerup", flushColorPreview);
  cpHue.addEventListener("lostpointercapture", flushColorPreview);

  // Manual HEX input (with or without #, supports paste)
  cpHex.addEventListener("input", () => {
    if (!cpState) return;
    const norm = normalizeHex(cpHex.value);
    if (!norm) {
      cpHex.classList.add("invalid");
      return;
    }
    cpHex.classList.remove("invalid");
    const rgb = hexToRgb(norm);
    const hsv = rgbToHsv(rgb.r, rgb.g, rgb.b);
    cpState.h = hsv.h;
    cpState.s = hsv.s;
    cpState.v = hsv.v;
    syncColorPickerUI("hex");
    emitColorPreview(cpState.currentHex);
  });
  cpHex.addEventListener("blur", () => {
    if (!cpState) return;
    cpHex.value = cpState.currentHex;
    cpHex.classList.remove("invalid");
  });

  // Manual R / G / B inputs
  function onRgbFieldInput() {
    if (!cpState) return;
    const r = clampInt(cpR.value, 0, 255, 0);
    const g = clampInt(cpG.value, 0, 255, 0);
    const b = clampInt(cpB.value, 0, 255, 0);
    const hsv = rgbToHsv(r, g, b);
    cpState.h = hsv.h;
    cpState.s = hsv.s;
    cpState.v = hsv.v;
    syncColorPickerUI("rgb");
    emitColorPreview(cpState.currentHex);
  }
  [cpR, cpG, cpB].forEach((el) => {
    el.addEventListener("input", onRgbFieldInput);
    el.addEventListener("blur", () => {
      if (cpState) syncColorPickerUI(null);
    });
  });

  // Close with commit on outside click; reposition on window resize/scroll
  document.addEventListener("pointerdown", (e) => {
    if (!cpState) return;
    if (cpEl.contains(e.target)) return;
    if (cpState.anchor && cpState.anchor.contains(e.target)) return;
    commitColorPicker();
  });
  window.addEventListener("resize", () => {
    if (cpState && cpState.anchor) positionColorPicker(cpState.anchor);
  });
  document.querySelector(".content").addEventListener("scroll", () => {
    if (cpState && cpState.anchor) positionColorPicker(cpState.anchor);
  }, { passive: true });

  function makeColorSwatch(hex, onPreview, onCommit) {
    const btn = document.createElement("button");
    btn.type = "button";
    btn.className = "color-swatch";
    btn.style.backgroundColor = hex;
    btn.title = hex;
    btn.onclick = (e) => {
      e.stopPropagation();
      openColorPicker(btn, hex, onPreview, onCommit);
    };
    return btn;
  }

  function activeIndicators() {
    return (state && state.indicators) || (state && state.config && state.config.indicators);
  }

  function renderIndicators() {
    const root = document.getElementById("indicatorsList");
    root.innerHTML = "";
    const badge = document.getElementById("indDeviceBadge");
    if (badge) {
      const devName = state.status && state.status.driver_name;
      if (devName) {
        badge.textContent = devName;
        badge.classList.remove("hidden");
      } else {
        badge.classList.add("hidden");
      }
    }
    const ind = activeIndicators();
    const perKey = !(state.status && state.status.per_key === false);
    const defs = [
      { key: "caps", label: "CAPS", cfg: ind.caps, on: state.locks.caps },
      { key: "num", label: "NUM", cfg: ind.num, on: state.locks.num },
      { key: "scroll", label: "SCROLL", cfg: ind.scroll, on: state.locks.scroll },
    ];
    for (const d of defs) {
      const row = document.createElement("div");
      row.className = "ind-row";

      const sw = document.createElement("label");
      sw.className = "switch";
      const chk = document.createElement("input");
      chk.type = "checkbox";
      chk.checked = d.cfg.enabled;
      chk.onchange = () => post({ cmd: "set_indicator_enabled", kind: d.key, enabled: chk.checked });
      const s = document.createElement("span");
      s.className = "slider-sw";
      sw.append(chk, s);

      const lbl = document.createElement("span");
      lbl.className = "ind-label";
      const txt = document.createElement("span");
      txt.textContent = d.label;
      lbl.appendChild(txt);
      if (d.on) {
        lbl.style.color = d.cfg.color;
        const dot = document.createElement("span");
        dot.className = "active-dot";
        dot.style.background = d.cfg.color;
        dot.style.boxShadow = `0 0 8px ${d.cfg.color}`;
        lbl.appendChild(dot);
      }

      let targetEl;
      if (perKey) {
        const btnKeys = document.createElement("button");
        btnKeys.className = "btn btn-sm ind-keys-btn";
        btnKeys.textContent = `${t("btn_keys")} (${d.cfg.keys.length})`;
        btnKeys.onclick = () => openKeysModal(d.key);
        targetEl = btnKeys;
      } else {
        const scope = document.createElement("span");
        scope.className = "ind-scope-tag";
        scope.textContent = t("ind_full_board");
        targetEl = scope;
      }

      const col = makeColorSwatch(
        d.cfg.color,
        (hex) => post({ cmd: "preview_indicator", kind: d.key, color: hex }),
        (hex) => post({ cmd: "set_indicator_color", kind: d.key, color: hex }),
      );

      row.append(sw, lbl, targetEl, col);
      root.appendChild(row);
    }
  }

  let effParamTimer = null;
  function sendEffectParamThrottled(key, value, immediate) {
    if (effParamTimer) {
      clearTimeout(effParamTimer);
      effParamTimer = null;
    }
    if (immediate) {
      post({ cmd: "set_device_effect_param", key, value });
    } else {
      effParamTimer = setTimeout(() => {
        effParamTimer = null;
        post({ cmd: "set_device_effect_param", key, value });
      }, 45);
    }
  }

  function pickLoc(enText, ruText) {
    const isRu = state && state.config && state.config.language === "ru";
    return (isRu && ruText) ? ruText : (enText || ruText || "");
  }

  function renderSleepTimeout() {
    const leftCol = document.getElementById("homeLeftCol");
    const card = document.getElementById("sleepCard");
    if (!leftCol || !card) return;
    const st = state && state.sleep_timeout;
    const opts = (st && st.options) || [];
    if (!st || !st.supported || opts.length === 0) {
      card.classList.add("hidden");
      leftCol.classList.remove("has-sleep");
      return;
    }
    card.classList.remove("hidden");
    leftCol.classList.add("has-sleep");

    const badge = document.getElementById("sleepDeviceBadge");
    if (badge) {
      const devName = state.status && state.status.driver_name;
      if (devName) {
        badge.textContent = devName;
        badge.classList.remove("hidden");
      } else {
        badge.classList.add("hidden");
      }
    }

    const hintEl = document.getElementById("sleepHint");
    const sel = document.getElementById("selSleepTimeout");
    if (!st.available) {
      if (fluentMenuTarget === sel) closeFluentMenu();
      sel.classList.add("hidden");
      if (hintEl) {
        if (st.required_transport) {
          hintEl.textContent = t("sleep_connect_via").replace("{transport}", st.required_transport);
        } else {
          hintEl.textContent = t("sleep_wake_device");
        }
        hintEl.classList.remove("hidden");
      }
      return;
    }

    if (hintEl) hintEl.classList.add("hidden");
    sel.classList.remove("hidden");
    sel.innerHTML = "";
    const cur = st.current_seconds;
    if (cur === null || cur === undefined) {
      const ph = document.createElement("option");
      ph.value = "";
      ph.textContent = "—";
      ph.disabled = true;
      ph.selected = true;
      sel.appendChild(ph);
    }
    let matched = false;
    for (const o of opts) {
      const opt = document.createElement("option");
      opt.value = String(o.seconds);
      opt.textContent = pickLoc(o.label, o.label_ru);
      if (cur === o.seconds) {
        opt.selected = true;
        matched = true;
      }
      sel.appendChild(opt);
    }
    if (cur !== null && cur !== undefined && !matched) {
      const custom = document.createElement("option");
      custom.value = String(cur);
      custom.textContent = `${cur}s`;
      custom.selected = true;
      sel.appendChild(custom);
    }
  }

  function renderEffects() {
    const card = document.getElementById("effectCard");
    if (!card) return;
    const effects = (state && state.effects) || [];
    if (effects.length <= 1) {
      card.classList.add("hidden");
      return;
    }
    card.classList.remove("hidden");

    const badge = document.getElementById("effectDeviceBadge");
    if (badge) {
      const devName = state.status && state.status.driver_name;
      if (devName) {
        badge.textContent = devName;
        badge.classList.remove("hidden");
      } else {
        badge.classList.add("hidden");
      }
    }

    const activeCfg = (state && state.active_effect) || { effect_id: "static", params: {} };
    const activeId = effects.some((e) => e.id === activeCfg.effect_id) ? activeCfg.effect_id : "static";
    const spec = effects.find((e) => e.id === activeId) || effects[0];

    const sel = document.getElementById("selDeviceEffect");
    sel.innerHTML = "";
    for (const eff of effects) {
      const opt = document.createElement("option");
      opt.value = eff.id;
      opt.textContent = pickLoc(eff.name, eff.name_ru);
      sel.appendChild(opt);
    }
    sel.value = spec.id;

    const btnReset = document.getElementById("btnResetEffect");
    const hasParams = Array.isArray(spec.params) && spec.params.length > 0;
    btnReset.classList.toggle("hidden", !hasParams);

    const descEl = document.getElementById("effectDesc");
    const descTxt = pickLoc(spec.description, spec.description_ru);
    if (descTxt && hasParams) {
      descEl.textContent = descTxt;
      descEl.classList.remove("hidden");
    } else {
      descEl.classList.add("hidden");
    }

    const grid = document.getElementById("effectParamsGrid");
    grid.innerHTML = "";
    if (!hasParams) {
      grid.classList.add("hidden");
      return;
    }
    grid.classList.remove("hidden");

    const curParams = activeCfg.params || {};
    for (const p of spec.params) {
      const val = (p.key in curParams) ? curParams[p.key] : p.default;
      const item = document.createElement("div");
      item.className = `eff-param eff-${p.kind}`;

      if (p.kind === "slider") {
        const top = document.createElement("div");
        top.className = "eff-param-head";
        const lbl = document.createElement("span");
        lbl.className = "eff-param-label";
        lbl.textContent = pickLoc(p.label, p.label_ru);
        const valSpan = document.createElement("span");
        valSpan.className = "eff-param-val";
        const numVal = Number(val ?? p.default ?? p.min ?? 0);
        valSpan.textContent = `${numVal}${p.unit || ""}`;
        top.append(lbl, valSpan);

        const rng = document.createElement("input");
        rng.type = "range";
        rng.className = "range";
        rng.min = String(p.min ?? 0);
        rng.max = String(p.max ?? 100);
        rng.step = String(p.step || 1);
        rng.value = String(numVal);
        rng.oninput = () => {
          const nv = Number(rng.value);
          valSpan.textContent = `${nv}${p.unit || ""}`;
          sendEffectParamThrottled(p.key, nv, false);
        };
        rng.onchange = () => {
          const nv = Number(rng.value);
          valSpan.textContent = `${nv}${p.unit || ""}`;
          sendEffectParamThrottled(p.key, nv, true);
        };
        item.append(top, rng);
      } else if (p.kind === "toggle") {
        const lbl = document.createElement("span");
        lbl.className = "eff-param-label";
        lbl.textContent = pickLoc(p.label, p.label_ru);

        const sw = document.createElement("label");
        sw.className = "switch";
        const chk = document.createElement("input");
        chk.type = "checkbox";
        chk.checked = Boolean(val);
        chk.onchange = () => sendEffectParamThrottled(p.key, chk.checked, true);
        const sl = document.createElement("span");
        sl.className = "slider-sw";
        sw.append(chk, sl);

        item.append(lbl, sw);
      } else if (p.kind === "select") {
        const lbl = document.createElement("span");
        lbl.className = "eff-param-label";
        lbl.textContent = pickLoc(p.label, p.label_ru);

        const psel = document.createElement("select");
        psel.className = "select eff-param-select";
        for (const o of (p.options || [])) {
          const opt = document.createElement("option");
          opt.value = o.value;
          opt.textContent = pickLoc(o.label, o.label_ru);
          psel.appendChild(opt);
        }
        psel.value = String(val ?? p.default ?? "");
        psel.onchange = () => sendEffectParamThrottled(p.key, psel.value, true);

        item.append(lbl, psel);
      }

      grid.appendChild(item);
    }
  }

  function renderLayouts() {
    const root = document.getElementById("layoutsList");
    root.innerHTML = "";
    const entries = Object.entries(state.config.layouts || {});
    for (const [lid, data] of entries) {
      const isActive = lid === state.active_layout;
      const card = document.createElement("div");
      card.className = "layout-card";
      card.style.borderColor = isActive ? data.color : "transparent";

      const head = document.createElement("div");
      head.className = "layout-head";

      const title = document.createElement("div");
      title.className = "layout-name";
      const nameSpan = document.createElement("span");
      nameSpan.textContent = state.layout_names[lid] || `ID: ${lid}`;
      title.appendChild(nameSpan);
      if (isActive) {
        title.style.color = "var(--accent)";
        const dot = document.createElement("span");
        dot.className = "active-dot";
        dot.style.background = "var(--accent)";
        dot.style.boxShadow = "0 0 8px var(--accent)";
        title.appendChild(dot);
      }

      const acts = document.createElement("div");
      acts.className = "row-inline";

      const col = makeColorSwatch(
        data.color,
        (hex) => post({ cmd: "preview_full", color: hex }),
        (hex) => post({ cmd: "set_layout_color", lid, color: hex }),
      );

      const del = document.createElement("button");
      del.className = "btn btn-sm btn-danger";
      del.textContent = "✕";
      del.onclick = () => post({ cmd: "delete_layout", lid });

      acts.append(col, del);
      head.append(title, acts);
      card.appendChild(head);

      for (const [field, lblKey] of [["day", "day_short"], ["night", "night_short"]]) {
        const srow = document.createElement("div");
        srow.className = "slider-row";
        const slbl = document.createElement("span");
        slbl.className = "muted small";
        slbl.textContent = t(lblKey);
        const range = document.createElement("input");
        range.type = "range";
        range.min = "0";
        range.max = "100";
        range.value = data[field];
        const pct = document.createElement("span");
        pct.className = "pct";
        pct.textContent = `${data[field]}%`;
        range.oninput = () => {
          const val = parseInt(range.value, 10);
          pct.textContent = `${val}%`;
          const tkey = `${lid}:${field}`;
          clearTimeout(brightnessTimers[tkey]);
          brightnessTimers[tkey] = setTimeout(() => {
            post({ cmd: "set_layout_brightness", lid, field, value: val });
          }, 40);
        };
        srow.append(slbl, range, pct);
        card.appendChild(srow);
      }

      root.appendChild(card);
    }
  }

  function splitLaunchLines(arg, idx) {
    const raw = (arg || "").split(/\r?\n/).map((s) => s.trim()).filter(Boolean);
    if (raw.length === 0) return [""];
    if (extraEmptyProgRow[idx]) return [...raw, ""];
    return raw;
  }

  function joinLaunchLines(lines) {
    return lines.map((s) => s.trim()).filter(Boolean).join("\n");
  }

  function renderHotkeys(force) {
    if (!force && (capturingHotkeyIdx !== null || isInteractingInside("hotkeysList"))) {
      return;
    }
    const root = document.getElementById("hotkeysList");
    root.innerHTML = "";
    const errSet = new Set(state.hotkey_errors || []);
    const saved = state.config.hotkeys || [];
    const list = draftHotkey ? [...saved, draftHotkey] : saved;

    list.forEach((hk, idx) => {
      const isDraft = draftHotkey !== null && idx === list.length - 1;
      const card = document.createElement("div");
      card.className = "hk-card";

      const top = document.createElement("div");
      top.className = "hk-top";

      const comboBtn = document.createElement("button");
      comboBtn.className = "btn hk-combo-btn" + (capturingHotkeyIdx === idx ? " capturing" : "");
      comboBtn.textContent = capturingHotkeyIdx === idx ? "..." : (hk.combo || t("hotkey_combo"));
      comboBtn.onclick = () => {
        capturingHotkeyIdx = capturingHotkeyIdx === idx ? null : idx;
        renderHotkeys(true);
      };

      const sel = document.createElement("select");
      sel.className = "select";
      for (const act of ["launch", "send_keys", "suspend", "shell"]) {
        const opt = document.createElement("option");
        opt.value = act;
        opt.textContent = t("action_" + act);
        if (hk.action === act) opt.selected = true;
        sel.appendChild(opt);
      }
      sel.onchange = () => {
        delete extraEmptyProgRow[idx];
        if (isDraft) {
          draftHotkey.action = sel.value;
          renderHotkeys(true);
          return;
        }
        const copy = structuredClone(state.config.hotkeys);
        copy[idx].action = sel.value;
        post({ cmd: "save_hotkeys", hotkeys: copy });
      };

      const del = document.createElement("button");
      del.className = "btn btn-sm btn-danger";
      del.textContent = t("btn_delete");
      del.onclick = () => {
        extraEmptyProgRow = {};
        if (isDraft) {
          draftHotkey = null;
          if (capturingHotkeyIdx === idx) capturingHotkeyIdx = null;
          renderHotkeys(true);
          return;
        }
        const copy = structuredClone(state.config.hotkeys);
        copy.splice(idx, 1);
        post({ cmd: "save_hotkeys", hotkeys: copy });
      };

      top.append(comboBtn, sel);
      if (!isDraft && errSet.has(hk.combo)) {
        const eb = document.createElement("span");
        eb.className = "hk-err";
        eb.textContent = "⚠ " + t("hotkey_err_badge");
        top.appendChild(eb);
      }
      const sp = document.createElement("div");
      sp.style.flex = "1";
      top.append(sp, del);

      card.appendChild(top);

      if (hk.action === "launch") {
        const lines = splitLaunchLines(hk.arg, idx);
        const progList = document.createElement("div");
        progList.className = "prog-list";

        const commitLines = (nextLines, keepEmptyRow) => {
          extraEmptyProgRow[idx] = !!keepEmptyRow;
          const joined = joinLaunchLines(nextLines);
          if (isDraft) {
            draftHotkey.arg = joined;
            renderHotkeys(true);
            return;
          }
          const copy = structuredClone(state.config.hotkeys);
          copy[idx].arg = joined;
          post({ cmd: "save_hotkeys", hotkeys: copy });
        };

        lines.forEach((line, pIdx) => {
          const prow = document.createElement("div");
          prow.className = "prog-row";

          const inp = document.createElement("input");
          inp.type = "text";
          inp.className = "input prog-input";
          inp.value = line;
          inp.title = line;
          inp.placeholder = t("hotkey_arg");
          inp.oninput = () => {
            inp.title = inp.value;
          };
          inp.onchange = () => {
            const next = [...lines];
            next[pIdx] = inp.value;
            commitLines(next, false);
          };

          const browseBtn = document.createElement("button");
          browseBtn.className = "btn btn-sm";
          browseBtn.textContent = t("btn_browse");
          browseBtn.onclick = () => {
            pendingBrowseTarget = { hkIdx: idx, lineIdx: pIdx };
            post({ cmd: "browse_file_for_hotkey", index: idx });
          };

          const rmBtn = document.createElement("button");
          rmBtn.className = "btn btn-sm btn-icon btn-danger";
          rmBtn.textContent = "×";
          rmBtn.title = t("btn_delete");
          rmBtn.onclick = () => {
            const next = [...lines];
            next.splice(pIdx, 1);
            commitLines(next, false);
          };

          prow.append(inp, browseBtn, rmBtn);
          progList.appendChild(prow);
        });

        const addRow = document.createElement("div");
        addRow.className = "prog-add-row";
        const addBtn = document.createElement("button");
        addBtn.className = "btn btn-sm";
        addBtn.textContent = t("btn_add_program");
        addBtn.onclick = () => {
          extraEmptyProgRow[idx] = true;
          renderHotkeys(true);
          const cards = root.querySelectorAll(".hk-card");
          const inputs = cards[idx] && cards[idx].querySelectorAll(".prog-input");
          if (inputs && inputs.length > 0) inputs[inputs.length - 1].focus();
        };
        addRow.appendChild(addBtn);

        card.append(progList, addRow);
      } else {
        const argEl = document.createElement("input");
        argEl.type = "text";
        argEl.className = "input";
        argEl.value = hk.arg || "";
        argEl.title = hk.arg || "";
        argEl.placeholder = t("hotkey_arg");
        argEl.oninput = () => {
          argEl.title = argEl.value;
        };
        argEl.onchange = () => {
          if (isDraft) {
            draftHotkey.arg = argEl.value;
            return;
          }
          const copy = structuredClone(state.config.hotkeys);
          copy[idx].arg = argEl.value;
          post({ cmd: "save_hotkeys", hotkeys: copy });
        };
        card.appendChild(argEl);
      }

      root.appendChild(card);
    });
  }

  function renderSettings() {
    document.getElementById("selLanguage").value = state.config.language;
    document.getElementById("selTheme").value = state.config.ui_theme;
    document.getElementById("selBackdrop").value = state.config.window_backdrop;
    document.getElementById("chkAutostart").checked = !!state.config.autostart;

    // Profiles
    const psel = document.getElementById("selProfile");
    psel.innerHTML = "";
    const noneOpt = document.createElement("option");
    noneOpt.value = "";
    noneOpt.textContent = t("profile_none");
    psel.appendChild(noneOpt);
    for (const name of Object.keys(state.config.profiles || {})) {
      const opt = document.createElement("option");
      opt.value = name;
      opt.textContent = name;
      if (name === state.config.active_profile) opt.selected = true;
      psel.appendChild(opt);
    }

    // Drivers catalog
    const dlist = document.getElementById("driversList");
    dlist.innerHTML = "";
    const dsel = document.getElementById("selActiveDriver");
    dsel.innerHTML = "";
    const autoOpt = document.createElement("option");
    autoOpt.value = "auto";
    autoOpt.textContent = t("driver_auto");
    dsel.appendChild(autoOpt);

    for (const d of state.drivers || []) {
      const chip = document.createElement("div");
      chip.className = "driver-chip" + (d.error ? " err" : "");
      chip.textContent = d.error ? `${d.source}: ${d.error}` : `${d.name} (${d.id} v${d.version})`;
      dlist.appendChild(chip);

      if (!d.error) {
        const opt = document.createElement("option");
        opt.value = d.id;
        opt.textContent = `${d.name} (${d.id})`;
        dsel.appendChild(opt);
      }
    }
    const orgbOpt = document.createElement("option");
    orgbOpt.value = "openrgb";
    orgbOpt.textContent = "OpenRGB SDK (TCP)";
    dsel.appendChild(orgbOpt);
    dsel.value = state.config.backend.active_driver || "auto";

    const idleEl = document.getElementById("inpIdlePause");
    if (document.activeElement !== idleEl) idleEl.value = state.config.backend.idle_pause_seconds;
    document.getElementById("chkOpenRgb").checked = !!state.config.backend.openrgb.enabled;
    const hEl = document.getElementById("inpOpenRgbHost");
    if (document.activeElement !== hEl) hEl.value = state.config.backend.openrgb.host;
    const pEl = document.getElementById("inpOpenRgbPort");
    if (document.activeElement !== pEl) pEl.value = state.config.backend.openrgb.port;
    const devEl = document.getElementById("inpOpenRgbDevice");
    if (document.activeElement !== devEl) devEl.value = state.config.backend.openrgb.device_name;
  }

  function renderAbout() {
    document.getElementById("brandVer").textContent = "v" + state.version;
    document.getElementById("aboutVer").textContent = "v" + state.version;
    const box = document.getElementById("pathsBox");
    box.textContent = "";
    const l1 = document.createElement("div");
    l1.textContent = `Config: ${state.paths.config_path}`;
    const l2 = document.createElement("div");
    l2.textContent = `Drivers: ${state.paths.drivers_dir}`;
    box.append(l1, l2);
  }

  function openKeysModal(indKey) {
    activeModalIndicator = indKey;
    const ind = activeIndicators();
    const keys = (ind && ind[indKey] && ind[indKey].keys) || [];
    modalSelectedKeys = new Set(keys);
    renderKeymapBoard();
    document.getElementById("keysModal").classList.remove("hidden");
  }

  function renderKeymapBoard() {
    const board = document.getElementById("keymapBoard");
    board.innerHTML = "";
    document.getElementById("keysCountBadge").textContent = `${t("keys_selected_count")}: ${modalSelectedKeys.size}`;
    const UNIT = 44;
    const rows = (state.keymap && state.keymap.rows) || [];
    for (const row of rows) {
      const rdiv = document.createElement("div");
      rdiv.className = "km-row";
      for (const cell of row) {
        const px = Math.round((cell.width || 1) * UNIT);
        if (!cell.name) {
          const sp = document.createElement("div");
          sp.className = "km-spacer";
          sp.style.width = px + "px";
          rdiv.appendChild(sp);
        } else {
          const btn = document.createElement("button");
          btn.className = "km-key" + (modalSelectedKeys.has(cell.name) ? " selected" : "");
          btn.style.width = px + "px";
          btn.textContent = cell.label || cell.name;
          btn.title = cell.name;
          btn.onclick = () => {
            if (modalSelectedKeys.has(cell.name)) modalSelectedKeys.delete(cell.name);
            else modalSelectedKeys.add(cell.name);
            renderKeymapBoard();
          };
          rdiv.appendChild(btn);
        }
      }
      board.appendChild(rdiv);
    }
  }

  function saveBackendSettings() {
    post({
      cmd: "set_backend_settings",
      active_driver: document.getElementById("selActiveDriver").value,
      idle_pause_seconds: clampInt(document.getElementById("inpIdlePause").value, 0, 86400, 65),
      openrgb_enabled: document.getElementById("chkOpenRgb").checked,
      openrgb_host: document.getElementById("inpOpenRgbHost").value.trim() || "127.0.0.1",
      openrgb_port: clampInt(document.getElementById("inpOpenRgbPort").value, 1, 65535, 6742),
      openrgb_device_name: document.getElementById("inpOpenRgbDevice").value.trim(),
    });
  }

  // Physical KeyboardEvent.code -> layout-independent hotkey name
  function codeToKeyName(code) {
    if (code.startsWith("Key")) return code.slice(3);
    if (code.startsWith("Digit")) return code.slice(5);
    if (/^F\d+$/.test(code)) return code;
    const map = {
      Backquote: "`", Minus: "-", Equal: "=", BracketLeft: "[", BracketRight: "]",
      Backslash: "\\", Semicolon: ";", Quote: "'", Comma: ",", Period: ".", Slash: "/",
      Space: "Space", Enter: "Enter", Tab: "Tab", Escape: "Esc", Backspace: "Backspace",
      Delete: "Delete", Insert: "Insert", Home: "Home", End: "End", PageUp: "PageUp",
      PageDown: "PageDown", ArrowUp: "Up", ArrowDown: "Down", ArrowLeft: "Left", ArrowRight: "Right",
    };
    return map[code] || null;
  }

  // --- Custom Fluent Dropdown Popover for all <select class="select"> ---
  const fluentMenuEl = document.getElementById("fluentMenu");

  function positionFluentMenu(anchor) {
    const margin = 8;
    const rect = anchor.getBoundingClientRect();
    const vw = window.innerWidth;
    const vh = window.innerHeight;
    const minW = Math.max(Math.round(rect.width), 120);
    fluentMenuEl.style.minWidth = minW + "px";

    const mw = fluentMenuEl.offsetWidth || minW;
    const mh = fluentMenuEl.offsetHeight || 160;

    let left = rect.left;
    if (left + mw > vw - margin) left = rect.right - mw;
    if (left + mw > vw - margin) left = vw - mw - margin;
    if (left < margin) left = margin;

    let top = rect.bottom + 5;
    if (top + mh > vh - margin) {
      const above = rect.top - mh - 5;
      top = above >= margin ? above : Math.max(margin, vh - mh - margin);
    }
    fluentMenuEl.style.left = Math.round(left) + "px";
    fluentMenuEl.style.top = Math.round(top) + "px";
  }

  function closeFluentMenu() {
    if (fluentMenuTarget) {
      fluentMenuTarget.classList.remove("menu-open");
      fluentMenuTarget = null;
    }
    fluentMenuFocusIdx = -1;
    if (fluentMenuEl) fluentMenuEl.classList.add("hidden");
  }

  function updateFluentMenuFocus(nextIdx) {
    const items = Array.from(fluentMenuEl.querySelectorAll(".fluent-menu-item:not(:disabled)"));
    if (items.length === 0) return;
    const clamped = ((nextIdx % items.length) + items.length) % items.length;
    fluentMenuFocusIdx = clamped;
    items.forEach((el, i) => el.classList.toggle("focused", i === clamped));
    items[clamped].scrollIntoView({ block: "nearest" });
  }

  function openFluentMenu(selectEl) {
    if (!fluentMenuEl || !selectEl || selectEl.disabled) return;
    if (fluentMenuTarget === selectEl) {
      closeFluentMenu();
      return;
    }
    closeFluentMenu();
    if (cpState) commitColorPicker();

    fluentMenuTarget = selectEl;
    selectEl.classList.add("menu-open");
    fluentMenuEl.innerHTML = "";

    const opts = Array.from(selectEl.options);
    let selectedBtn = null;
    opts.forEach((opt) => {
      const btn = document.createElement("button");
      btn.type = "button";
      btn.className = "fluent-menu-item" + (opt.selected ? " selected" : "");
      btn.disabled = opt.disabled;
      btn.dataset.value = opt.value;

      const txt = document.createElement("span");
      txt.textContent = opt.textContent;
      btn.appendChild(txt);

      if (opt.selected && !opt.disabled) {
        const chk = document.createElement("span");
        chk.className = "fluent-menu-check";
        chk.textContent = "✓";
        btn.appendChild(chk);
        selectedBtn = btn;
      }

      btn.addEventListener("mousedown", (ev) => {
        ev.preventDefault();
        ev.stopPropagation();
        if (opt.disabled) return;
        const target = fluentMenuTarget;
        closeFluentMenu();
        if (target && target.value !== opt.value) {
          target.value = opt.value;
          target.dispatchEvent(new Event("change", { bubbles: true }));
        }
      });
      fluentMenuEl.appendChild(btn);
    });

    fluentMenuEl.classList.remove("hidden");
    positionFluentMenu(selectEl);
    if (selectedBtn) {
      selectedBtn.scrollIntoView({ block: "nearest" });
    }
  }

  document.addEventListener("mousedown", (e) => {
    const sel = e.target && e.target.closest ? e.target.closest("select.select") : null;
    if (sel) {
      e.preventDefault();
      sel.focus();
      openFluentMenu(sel);
      return;
    }
    if (fluentMenuTarget && !fluentMenuEl.contains(e.target)) {
      closeFluentMenu();
    }
  });
  window.addEventListener("resize", () => {
    if (fluentMenuTarget) positionFluentMenu(fluentMenuTarget);
  });
  document.querySelector(".content").addEventListener("scroll", () => {
    if (fluentMenuTarget) positionFluentMenu(fluentMenuTarget);
  }, { passive: true });

  window.addEventListener("keydown", (e) => {
    if (fluentMenuTarget) {
      const items = Array.from(fluentMenuEl.querySelectorAll(".fluent-menu-item:not(:disabled)"));
      if (e.key === "Escape") {
        e.preventDefault();
        e.stopPropagation();
        closeFluentMenu();
      } else if (e.key === "ArrowDown") {
        e.preventDefault();
        updateFluentMenuFocus(fluentMenuFocusIdx + 1);
      } else if (e.key === "ArrowUp") {
        e.preventDefault();
        updateFluentMenuFocus(fluentMenuFocusIdx <= 0 ? items.length - 1 : fluentMenuFocusIdx - 1);
      } else if (e.key === "Enter" || e.key === " ") {
        e.preventDefault();
        const active = items[fluentMenuFocusIdx];
        if (active) active.dispatchEvent(new MouseEvent("mousedown", { bubbles: true }));
        else closeFluentMenu();
      }
      return;
    }
    const activeSel = document.activeElement && document.activeElement.matches && document.activeElement.matches("select.select")
      ? document.activeElement
      : null;
    if (activeSel && (e.key === " " || e.key === "Enter" || e.key === "ArrowDown")) {
      e.preventDefault();
      openFluentMenu(activeSel);
      return;
    }
    if (cpState) {
      if (e.key === "Escape") {
        e.preventDefault();
        e.stopPropagation();
        cancelColorPicker();
      } else if (e.key === "Enter") {
        e.preventDefault();
        e.stopPropagation();
        commitColorPicker();
      }
      return;
    }
    if (capturingHotkeyIdx === null) return;
    e.preventDefault();
    e.stopPropagation();
    if (e.code === "Escape") {
      capturingHotkeyIdx = null;
      renderHotkeys(true);
      return;
    }
    const main = codeToKeyName(e.code);
    if (!main) return;
    const mods = [];
    if (e.ctrlKey) mods.push("Ctrl");
    if (e.altKey) mods.push("Alt");
    if (e.shiftKey) mods.push("Shift");
    if (e.metaKey) mods.push("Win");
    if (mods.length === 0) return;
    const combo = [...mods, main].join("+");
    const saved = structuredClone((state && state.config && state.config.hotkeys) || []);
    const isDraft = draftHotkey !== null && capturingHotkeyIdx === saved.length;
    if (isDraft) {
      saved.push({ combo, action: draftHotkey.action, arg: draftHotkey.arg });
      draftHotkey = null;
    } else if (saved[capturingHotkeyIdx]) {
      saved[capturingHotkeyIdx].combo = combo;
    }
    capturingHotkeyIdx = null;
    post({ cmd: "save_hotkeys", hotkeys: saved });
  });

  // Navigation
  document.querySelectorAll(".nav-btn").forEach((btn) => {
    btn.onclick = () => {
      document.querySelectorAll(".nav-btn").forEach((b) => b.classList.remove("active"));
      document.querySelectorAll(".page").forEach((p) => p.classList.remove("active"));
      btn.classList.add("active");
      document.getElementById("page-" + btn.dataset.page).classList.add("active");
    };
  });

  // Static bindings
  document.getElementById("btnReconnect").onclick = () => post({ cmd: "reconnect" });
  document.getElementById("btnReloadDrivers").onclick = () => post({ cmd: "reload_drivers" });
  document.getElementById("btnImportLegacy").onclick = () => post({ cmd: "import_legacy_dialog" });
  document.getElementById("btnAddLayout").onclick = () => post({ cmd: "add_current_layout" });
  document.getElementById("btnRescanLayouts").onclick = () => post({ cmd: "rescan_layouts" });
  document.getElementById("btnAddHotkey").onclick = () => {
    const savedLen = ((state && state.config && state.config.hotkeys) || []).length;
    draftHotkey = { combo: "", action: "launch", arg: "" };
    capturingHotkeyIdx = savedLen;
    renderHotkeys(true);
  };

  document.getElementById("nightStart").oninput = () =>
    renderNightTimeline(
      document.getElementById("nightStart").value,
      document.getElementById("nightEnd").value,
    );
  document.getElementById("nightEnd").oninput = document.getElementById("nightStart").oninput;

  document.getElementById("nightStart").onchange = () => {
    const start = clampInt(document.getElementById("nightStart").value, 0, 23, 21);
    const end = clampInt(document.getElementById("nightEnd").value, 0, 23, 8);
    renderNightTimeline(start, end);
    post({ cmd: "set_night_hours", start, end });
  };
  document.getElementById("nightEnd").onchange = document.getElementById("nightStart").onchange;

  setInterval(() => {
    if (state) {
      renderNightTimeline(
        document.getElementById("nightStart").value,
        document.getElementById("nightEnd").value,
      );
    }
  }, 60000);

  document.getElementById("selLanguage").onchange = (e) => post({ cmd: "set_language", lang: e.target.value });
  document.getElementById("selTheme").onchange = (e) => post({ cmd: "set_theme", theme: e.target.value });
  document.getElementById("selBackdrop").onchange = (e) => post({ cmd: "set_backdrop", backdrop: e.target.value });
  document.getElementById("chkAutostart").onchange = (e) => post({ cmd: "set_autostart", enabled: e.target.checked });

  document.getElementById("selProfile").onchange = (e) => {
    if (e.target.value) post({ cmd: "apply_profile", name: e.target.value });
  };
  document.getElementById("btnSaveProfile").onclick = () => {
    const inp = document.getElementById("inpProfileName");
    const name = inp.value.trim();
    if (name) {
      post({ cmd: "save_profile", name });
      inp.value = "";
    }
  };
  document.getElementById("btnDeleteProfile").onclick = () => {
    const name = document.getElementById("selProfile").value;
    if (name) post({ cmd: "delete_profile", name });
  };

  ["selActiveDriver", "inpIdlePause", "chkOpenRgb", "inpOpenRgbHost", "inpOpenRgbPort", "inpOpenRgbDevice"]
    .forEach((id) => {
      document.getElementById(id).onchange = saveBackendSettings;
    });

  document.getElementById("btnKeysClear").onclick = () => {
    modalSelectedKeys.clear();
    renderKeymapBoard();
  };
  document.getElementById("btnKeysCancel").onclick = () => {
    document.getElementById("keysModal").classList.add("hidden");
    activeModalIndicator = null;
  };
  document.getElementById("btnKeysSave").onclick = () => {
    if (activeModalIndicator) {
      post({
        cmd: "set_indicator_keys",
        kind: activeModalIndicator,
        keys: Array.from(modalSelectedKeys).sort(),
      });
    }
    document.getElementById("keysModal").classList.add("hidden");
    activeModalIndicator = null;
  };

  document.getElementById("selDeviceEffect").onchange = (e) => {
    post({ cmd: "set_device_effect", effect_id: e.target.value });
  };
  document.getElementById("btnResetEffect").onclick = () => {
    post({ cmd: "reset_device_effect_params" });
  };
  document.getElementById("selSleepTimeout").onchange = (e) => {
    const secs = parseInt(e.target.value, 10);
    if (!Number.isNaN(secs) && secs > 0) {
      post({ cmd: "set_sleep_timeout", seconds: secs });
    }
  };

  window.__ukldState = (newState) => {
    state = newState;
    applyThemeAndBackdrop();
    applyI18n();
    renderStatus();
    renderNight();
    if (!cpState && !fluentMenuTarget) renderSleepTimeout();
    if (!cpState && !fluentMenuTarget && !isInteractingInside("indicatorsList")) renderIndicators();
    if (!cpState && !fluentMenuTarget && !isInteractingInside("effectCard")) renderEffects();
    if (!cpState && !fluentMenuTarget && !isInteractingInside("layoutsList")) renderLayouts();
    if (!fluentMenuTarget) renderHotkeys(false);
    if (!fluentMenuTarget) renderSettings();
    renderAbout();
  };

  window.__ukldBrowseResult = (index, path) => {
    if (!state) return;
    const target = pendingBrowseTarget;
    pendingBrowseTarget = null;
    const saved = structuredClone(state.config.hotkeys || []);
    const quoted = path.includes(" ") ? `"${path}"` : path;

    const applyToEntry = (entry) => {
      const lines = splitLaunchLines(entry.arg, index);
      if (target && target.hkIdx === index && target.lineIdx >= 0 && target.lineIdx < lines.length) {
        lines[target.lineIdx] = quoted;
      } else {
        lines.push(quoted);
      }
      extraEmptyProgRow[index] = false;
      entry.arg = joinLaunchLines(lines);
    };

    if (draftHotkey !== null && index === saved.length) {
      applyToEntry(draftHotkey);
      renderHotkeys(true);
      return;
    }
    if (!saved[index]) return;
    applyToEntry(saved[index]);
    post({ cmd: "save_hotkeys", hotkeys: saved });
  };

  post({ cmd: "ready" });
})();
