const { invoke } = window.__TAURI__.core;
const $ = id => document.getElementById(id);
let shortcut = '', recording = false;

function pretty(s) {
  return s.replace(/Cmd/g, '⌘').replace(/Ctrl/g, '⌃').replace(/Alt/g, '⌥').replace(/Shift/g, '⇧').replace(/\+/g, ' ');
}
function renderSc() { $('sc').textContent = recording ? 'এখন কী চাপুন… (বাতিল: Esc)' : pretty(shortcut); }

function toAccel(e) {
  const m = [];
  if (e.ctrlKey) m.push('Ctrl');
  if (e.altKey) m.push('Alt');
  if (e.shiftKey) m.push('Shift');
  if (e.metaKey) m.push('Cmd');
  let k = e.code;
  if (/^Key[A-Z]$/.test(k)) k = k.slice(3);
  else if (/^Digit\d$/.test(k)) k = k.slice(5);
  else if (!/^(Space|F\d+|Enter|Tab|Backspace)$/.test(k)) return null;
  const isF = /^F\d+$/.test(k);
  if (!(m.includes('Ctrl') || m.includes('Alt') || m.includes('Cmd') || isF)) return null;
  return [...m, k].join('+');
}

async function load() {
  const s = await invoke('get_settings');
  $('key').value = s.api_key;
  $('lang').value = s.language;
  $('restore').checked = s.restore_clipboard;
  shortcut = s.shortcut;
  renderSc();
}
async function refreshStatus() {
  try { $('status').textContent = (await invoke('get_status')) || '—'; } catch (e) {}
}

$('rec').onclick = () => { recording = true; renderSc(); };
window.addEventListener('keydown', e => {
  if (!recording) return;
  e.preventDefault();
  if (e.key === 'Escape') { recording = false; renderSc(); return; }
  if (/^(Control|Shift|Alt|Meta)(Left|Right)$/.test(e.code)) return;
  const a = toAccel(e);
  if (!a) { $('sc').textContent = 'সঙ্গে ⌘ / ⌃ / ⌥ দিন (অক্ষর, সংখ্যা বা Space)'; return; }
  shortcut = a;
  recording = false;
  renderSc();
}, true);

$('save').onclick = async () => {
  try {
    await invoke('save_settings', {
      settings: {
        api_key: $('key').value.trim(),
        language: $('lang').value,
        shortcut,
        restore_clipboard: $('restore').checked
      }
    });
    $('msg').style.color = '';
    $('msg').textContent = '✓ সেভ হয়েছে';
  } catch (e) {
    $('msg').style.color = '#e5484d';
    $('msg').textContent = String(e);
  }
};
$('acc').onclick = async () => {
  const ok = await invoke('check_accessibility');
  $('msg').style.color = '';
  $('msg').textContent = ok ? '✓ Accessibility অনুমতি আছে' : 'System Settings খুলে VoiceTyper-কে Accessibility-তে অন করুন, তারপর অ্যাপ আবার চালু করুন।';
};

load();
refreshStatus();
setInterval(refreshStatus, 2000);
