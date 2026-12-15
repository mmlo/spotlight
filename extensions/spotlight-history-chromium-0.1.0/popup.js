const historyPermission = {permissions: ["history"]};
const statusLine = document.getElementById("status");
const button = document.getElementById("toggle");
const retry = document.getElementById("retry");
let enabled = false;
let busy = false;

const descriptions = {
  connected: "Conectado neste perfil.",
  connecting: "Conectando ao Spotlight…",
  disabled: "Histórico não autorizado neste perfil.",
  disconnected: "Sem conexão com o Spotlight.",
  "host-unavailable": "Spotlight não encontrado. Verifique se o conector local está instalado para este navegador.",
  error: "Não foi possível verificar a conexão."
};
async function render(type = "status") {
  try {
    const reply = await chrome.runtime.sendMessage({type});
    enabled = reply?.enabled === true;
    statusLine.textContent = descriptions[reply?.status] || descriptions.error;
    button.textContent = enabled ? "Desconectar e revogar acesso" : "Conectar este perfil";
    retry.hidden = !enabled || reply?.status === "connected";
  } catch {
    statusLine.textContent = descriptions.error;
  } finally {
    button.disabled = busy;
    retry.disabled = busy;
  }
}

button.addEventListener("click", async () => {
  if (busy) return;
  busy = true;
  button.disabled = true;
  retry.disabled = true;
  try {
    if (enabled) {
      await chrome.storage.local.set({enabled: false});
      await chrome.permissions.remove(historyPermission);
    } else {
      // Chrome requires the optional permission request to start during the click.
      const granted = await chrome.permissions.request(historyPermission);
      if (!granted) {
        statusLine.textContent = "Permissão não concedida. Nenhum histórico foi consultado.";
        return;
      }
      await chrome.storage.local.set({enabled: true});
    }
    await render("refresh");
    // Chrome reports failures to launch the host asynchronously.
    setTimeout(() => { if (!busy) void render(); }, 400);
  } catch {
    statusLine.textContent = "Não foi possível atualizar a autorização.";
  } finally {
    busy = false;
    button.disabled = false;
    retry.disabled = false;
  }
});
retry.addEventListener("click", () => {
  if (!busy) void render("refresh").then(() => setTimeout(() => {
    if (!busy) void render();
  }, 400));
});
void render();
