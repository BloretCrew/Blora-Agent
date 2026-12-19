const message = document.querySelector("#message");
const connect = document.querySelector("#connect");
const start = document.querySelector("#start");

async function invoke(command) {
  if (!window.__TAURI_INTERNALS__?.invoke) {
    throw new Error("桌面宿主尚未就绪");
  }
  return window.__TAURI_INTERNALS__.invoke(command);
}

async function connectToService() {
  connect.disabled = true;
  start.hidden = true;
  message.textContent = "正在连接本机 Blora 服务。";
  try {
    await invoke("open_session");
    message.textContent = "已连接";
  } catch (error) {
    message.textContent = String(error);
    start.hidden = false;
  } finally {
    connect.disabled = false;
  }
}

connect.addEventListener("click", () => {
  void connectToService();
});

start.addEventListener("click", async () => {
  start.disabled = true;
  connect.disabled = true;
  message.textContent = "正在启动 Blora 后台服务。";
  try {
    await invoke("start_service");
    await connectToService();
  } catch (error) {
    message.textContent = String(error);
  } finally {
    start.disabled = false;
    connect.disabled = false;
  }
});

if (document.readyState === "loading") {
  window.addEventListener("DOMContentLoaded", () => {
    void connectToService();
  });
} else {
  void connectToService();
}
