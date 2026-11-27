const { invoke } = window.__TAURI__.core;
const statusText = document.getElementById('status');
const restart = document.getElementById('restart');
const details = document.getElementById('details');
const stderr = document.getElementById('stderr');

async function refresh() {
  try {
    const status = await invoke('service_status');
    const failed = status.phase === 'failed';
    statusText.textContent = failed ? status.error : '正在启动本地服务…';
    restart.hidden = details.hidden = !failed;
    stderr.textContent = failed ? status.stderr || '没有 stderr 输出。' : '';
  } catch (error) {
    statusText.textContent = String(error);
  }
  setTimeout(refresh, 300);
}

restart.addEventListener('click', async () => {
  restart.disabled = true;
  try {
    await invoke('restart_service');
  } catch (error) {
    statusText.textContent = String(error);
  } finally {
    restart.disabled = false;
  }
});
refresh();
