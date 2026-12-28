import { createRoot } from "react-dom/client";
import "./app.css";

async function boot() {
  // In a plain browser there is no backend, so development uses canned data.
  if (import.meta.env.DEV && !("__TAURI_INTERNALS__" in window)) (await import("./mock")).install();
  const { default: App } = await import("./App");
  createRoot(document.getElementById("root")!).render(<App />);
}
void boot();
