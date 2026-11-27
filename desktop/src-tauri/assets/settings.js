const { invoke } = window.__TAURI__.core;
const fields = document.getElementById('fields');
const result = document.getElementById('result');
const shortcut = document.getElementById('shortcut');
const checks = ['autostart', 'closeToTray', 'notifyOnFinish', 'floatWindow'];

async function load() {
  try {
    const settings = await invoke('desktop_settings');
    shortcut.value = settings.shortcut;
    for (const key of checks) document.getElementById(key).checked = settings[key];
    fields.disabled = false;
  } catch (error) {
    result.textContent = String(error);
  }
}

document.getElementById('preferences').addEventListener('submit', async event => {
  event.preventDefault();
  fields.disabled = true;
  try {
    const settings = { shortcut: shortcut.value.trim() };
    for (const key of checks) settings[key] = document.getElementById(key).checked;
    await invoke('save_desktop_settings', { settings });
    result.textContent = '已保存。';
  } catch (error) {
    result.textContent = String(error);
  } finally {
    fields.disabled = false;
  }
});
document.getElementById('home').addEventListener('click', async () => {
  try { await invoke('open_home'); }
  catch (error) { result.textContent = String(error); }
});
load();
