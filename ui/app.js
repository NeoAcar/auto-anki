const { invoke } = window.__TAURI__.core;
const { listen } = window.__TAURI__.event;
const $ = id => document.getElementById(id);
const set = (id, text) => { $(id).textContent = text ?? ''; };
const layout = (kind, html) => { document.body.className = kind; document.body.innerHTML = html; };
const showError = (id, e) => set(id, typeof e === 'string' ? e : 'İşlem tamamlanamadı.');

let pendingToast, pendingEntry, pendingCapture;
window.showToast = value => { pendingToast = value; if ($('toast-title')) renderToast(value); };
window.showEntry = value => { pendingEntry = value; if ($('entry-form')) renderEntry(value); };
window.showCapture = () => { pendingCapture = true; if ($('preview')) renderCapture(); };

function renderToast(value) {
  document.body.classList.toggle('error', value.error);
  set('toast-title', value.title); set('toast-message', value.message); set('toast-detail', value.detail);
}

function toast() {
  layout('toast', '<div class="toast-card"><strong id="toast-title"></strong><div id="toast-message"></div><div id="toast-detail"></div></div>');
  if (pendingToast) renderToast(pendingToast);
}

function renderEntry(value) {
  $('entry-form').classList.toggle('edit', value.edit);
  $('term').value = value.term;
  $('translation').value = value.translation;
  $('example').value = value.example;
  $('term').readOnly = value.edit;
  $('entry-ocr').hidden = value.edit;
  set('entry-message', value.message);
  set('entry-submit', value.edit ? 'Kaydet' : 'Ekle');
  set('entry-error', '');
  requestAnimationFrame(() => (value.edit ? $(value.translation ? 'example' : 'translation') : $('term')).focus());
}

function entry() {
  layout('entry', '<main><form id="entry-form"><p id="entry-message"></p><input id="term" aria-label="İngilizce kelime veya ifade" placeholder="Kelime veya ifade" maxlength="240" autocomplete="off" required><div class="draft"><label for="translation">Türkçe karşılık</label><input id="translation" maxlength="240"><label for="example">İngilizce örnek</label><textarea id="example" maxlength="400" rows="2"></textarea></div><button class="primary" id="entry-submit">Ekle</button><button class="secondary" type="button" id="entry-ocr">OCR</button><p id="entry-error" class="feedback" role="status"></p></form></main>');
  $('entry-ocr').onclick = async () => {
    try { await invoke('entry_ocr'); }
    catch (e) {
      showError('entry-error', e);
      await invoke('entry_feedback', { edit: false, error: true });
    }
  };
  document.addEventListener('keydown', e => { if (e.key === 'Escape') invoke('dismiss'); });
  $('entry-form').onsubmit = async e => {
    e.preventDefault();
    $('entry-submit').disabled = true;
    set('entry-error', '');
    const edit = $('entry-form').classList.contains('edit');
    try {
      const draft = edit ?
        { translation: $('translation').value.trim(), example: $('example').value.trim() } : null;
      await invoke('submit_entry', { term: $('term').value, draft });
    } catch (e) {
      showError('entry-error', e);
      await invoke('entry_feedback', { edit, error: true });
    }
    finally { $('entry-submit').disabled = false; }
  };
  if (pendingEntry) renderEntry(pendingEntry);
}

let captureUrl, origin, imageReady = false, captureGeneration = 0;
async function renderCapture() {
  const generation = ++captureGeneration;
  imageReady = false;
  origin = null;
  $('region').hidden = true;
  set('capture-hint', 'Okunacak alanı sürükle   ·   Esc ile çık');
  try {
    const data = await invoke('capture_image');
    if (generation !== captureGeneration) return;
    const next = URL.createObjectURL(new Blob([new Uint8Array(data)], { type: 'image/jpeg' }));
    const previous = captureUrl;
    captureUrl = next;
    $('preview').src = next;
    await $('preview').decode();
    if (previous) URL.revokeObjectURL(previous);
    if (generation === captureGeneration) imageReady = true;
  } catch (e) {
    if (generation === captureGeneration) showError('capture-hint', e);
  }
}

function capture() {
  layout('capture', '<img id="preview" alt="" draggable="false"><div class="capture-shade"></div><div id="region" hidden></div><div id="capture-hint" role="status">Okunacak alanı sürükle   ·   Esc ile çık</div>');
  const region = $('region');
  document.addEventListener('contextmenu', e => { e.preventDefault(); close(); });
  document.addEventListener('keydown', e => { if (e.key === 'Escape') close(); });
  function close() {
    ++captureGeneration;
    imageReady = false;
    origin = null;
    $('preview').removeAttribute('src');
    if (captureUrl) URL.revokeObjectURL(captureUrl);
    captureUrl = null;
    invoke('dismiss');
  }
  function rect(e) {
    return { left: Math.min(origin.x, e.clientX), top: Math.min(origin.y, e.clientY),
      right: Math.max(origin.x, e.clientX), bottom: Math.max(origin.y, e.clientY) };
  }
  document.onpointerdown = e => {
    if (e.button !== 0 || !imageReady) return;
    origin = { x: e.clientX, y: e.clientY };
    document.body.setPointerCapture(e.pointerId);
  };
  document.onpointermove = e => {
    if (!origin) return;
    const r = rect(e);
    region.hidden = false;
    Object.assign(region.style, { left: r.left + 'px', top: r.top + 'px',
      width: (r.right - r.left) + 'px', height: (r.bottom - r.top) + 'px' });
  };
  document.onpointercancel = () => { origin = null; region.hidden = true; };
  document.onpointerup = e => {
    if (!origin) return;
    const r = rect(e);
    origin = null;
    if (r.right - r.left < 5 || r.bottom - r.top < 5) { region.hidden = true; return; }
    imageReady = false;
    $('preview').removeAttribute('src');
    if (captureUrl) URL.revokeObjectURL(captureUrl);
    captureUrl = null;
    invoke('capture_region', { region: { left: r.left / innerWidth, top: r.top / innerHeight,
      right: r.right / innerWidth, bottom: r.bottom / innerHeight } }).catch(e => showError('capture-hint', e));
  };
  if (pendingCapture) renderCapture();
}

function mode() {
  const provider = $('provider').value;
  $('api-settings').hidden = provider !== 'gemini';
  $('chatgpt-settings').hidden = provider !== 'chatgpt';
}

function setupChatGpt() {
  const details = document.createElement('div');
  details.id = 'chatgpt-settings';
  details.className = 'data-line';
  details.hidden = true;
  details.innerHTML = '<span id="chatgpt-status" role="status"></span><button type="button" id="chatgpt-link" class="secondary">ChatGPT ile bağlan</button>';
  $('api-settings').after(details);
  $('provider').add(new Option('ChatGPT aboneliği', 'chatgpt'), $('provider').options[1]);
  let connected = false;
  async function refresh() {
    const account = await invoke('chatgpt_account');
    connected = Boolean(account);
    set('chatgpt-status', account ?? '');
    set('chatgpt-link', connected ? 'Bağlantıyı kes' : 'ChatGPT ile bağlan');
  }
  $('chatgpt-link').onclick = async () => {
    $('chatgpt-link').disabled = true;
    set('settings-result', '');
    if (!connected) set('chatgpt-status', 'Tarayıcıda devam et.');
    try { await invoke(connected ? 'disconnect_chatgpt' : 'connect_chatgpt'); }
    catch (e) { showError('settings-result', e); }
    finally {
      try { await refresh(); } catch (e) { showError('chatgpt-status', e); }
      $('chatgpt-link').disabled = false;
    }
  };
  return refresh;
}

async function refreshDecks(preferred) {
  const input = $('deck');
  const selected = preferred ?? input.value;
  $('refresh-decks').disabled = true;
  set('anki-pill', 'Anki aranıyor');
  try {
    const names = await invoke('list_decks');
    input.replaceChildren(new Option('Deste seç', ''), ...names.map(name => new Option(name, name)));
    if (selected && !names.includes(selected)) input.add(new Option(selected + ' (bulunamadı)', selected));
    input.value = selected;
    $('anki-pill').classList.add('online');
    set('anki-pill', 'Anki bağlı');
    $('new-deck').disabled = false;
  } catch {
    if (selected && !Array.from(input.options).some(x => x.value === selected)) input.add(new Option(selected, selected));
    input.value = selected;
    $('anki-pill').classList.remove('online');
    set('anki-pill', 'Anki kapalı');
    $('new-deck').disabled = true;
  } finally { $('refresh-decks').disabled = false; }
}

async function main() {
  layout('settings', '<main><header><h1>Ayarlar</h1><span id="anki-pill" class="status">Anki aranıyor</span></header><form id="settings-form"><section class="panel"><label for="deck">Anki destesi</label><div class="deck-line"><select id="deck"><option value="">Deste seç</option></select><button type="button" class="secondary" id="refresh-decks">Yenile</button><button type="button" class="secondary" id="new-deck">Yeni deste</button></div><div id="create-deck-box" class="deck-line" hidden><input id="deck-name" maxlength="100" placeholder="Deste adı" aria-label="Yeni deste adı"><button type="button" class="secondary" id="create-deck">Oluştur</button></div></section><section class="panel"><label for="provider">Çeviri motoru</label><select id="provider"><option value="local">Sözlük (Offline)</option><option value="gemini">Gemini API</option></select><div id="local-settings" class="data-line"><span id="offline-status" role="status"></span><button class="secondary" type="button" id="download">Veriyi indir</button></div><div id="api-settings" class="api-fields" hidden><label for="api-key">API anahtarı</label><input id="api-key" type="password" autocomplete="new-password"><label for="model">Model</label><input id="model"></div></section><section class="panel"><label for="shortcut">Kısayol</label><input class="shortcut" id="shortcut" readonly></section><footer><label class="startup"><input type="checkbox" id="startup"> Windows ile başlat</label><button class="primary" id="save">Kaydet</button></footer><p id="settings-result" class="feedback" role="status"></p></form><section class="activity" hidden id="last-activity" role="status"><strong id="last-title"></strong><span id="last-message"></span><span id="last-detail"></span></section></main>');

  const settings = await invoke('get_settings');
  const keySlot = $('shortcut');
  const inputCode = /^(Key[A-Z]|Digit[0-9]|F([1-9]|1[0-9]|2[0-4]))$/;
  keySlot.value = settings.shortcut;
  keySlot.onkeydown = e => {
      if (['Tab', 'Escape'].includes(e.key)) return;
      e.preventDefault();
      const mods = [e.ctrlKey && 'Ctrl', e.shiftKey && 'Shift', e.altKey && 'Alt', e.metaKey && 'Super'].filter(Boolean);
      if (!mods.length || !inputCode.test(e.code)) return;
      keySlot.value = [...mods, e.code.replace(/^Key|^Digit/, '')].join('+');
  };
  $('startup').checked = settings.startup;
  $('model').value = settings.model;
  const refreshChatGpt = setupChatGpt();
  $('provider').value = settings.provider;
  $('provider').onchange = mode;
  mode();
  $('refresh-decks').onclick = () => refreshDecks();
  $('new-deck').onclick = () => { $('create-deck-box').hidden = !$('create-deck-box').hidden; $('deck-name').focus(); };
  $('create-deck').onclick = async () => {
    const name = $('deck-name').value.trim();
    $('create-deck').disabled = true;
    try {
      await invoke('create_deck', { name });
      $('create-deck-box').hidden = true;
      $('deck-name').value = '';
      await refreshDecks(name);
    } catch (e) { showError('settings-result', e); }
    finally { $('create-deck').disabled = false; }
  };
  $('deck-name').onkeydown = e => { if (e.key === 'Enter') { e.preventDefault(); $('create-deck').click(); } };
  async function ready() {
    const installed = await invoke('offline_ready');
    set('offline-status', installed ? 'Yerel veri hazır' : 'Yaklaşık 13 MB');
    set('download', installed ? 'Doğrula' : 'Veriyi indir');
  }
  $('download').onclick = async () => {
    $('download').disabled = true;
    set('offline-status', 'Yerel veri hazırlanıyor…');
    try { await invoke('install_offline'); await ready(); }
    catch (e) { showError('offline-status', e); }
    finally { $('download').disabled = false; }
  };
  $('settings-form').onsubmit = async e => {
    e.preventDefault();
    $('save').disabled = true;
    try {
      await invoke('save_settings', { settings: {
        deck: $('deck').value, provider: $('provider').value,
        model: $('model').value.trim(), shortcut: keySlot.value, startup: $('startup').checked
      }, apiKey: $('api-key').value });
      $('api-key').value = '';
      set('settings-result', 'Ayarlar kaydedildi.');
    } catch (e) { showError('settings-result', e); }
    finally { $('save').disabled = false; }
  };
  await listen('activity', ({ payload }) => {
    $('last-activity').hidden = false;
    set('last-title', payload.title); set('last-message', payload.message); set('last-detail', payload.detail);
  });
  await Promise.all([refreshDecks(settings.deck), ready(), refreshChatGpt().catch(e => showError('chatgpt-status', e))]);
}

invoke('ui_kind').then(kind => {
  if (kind === 'toast') toast();
  else if (kind === 'entry') entry();
  else if (kind === 'capture') capture();
  else main().catch(e => showError('settings-result', e));
});
