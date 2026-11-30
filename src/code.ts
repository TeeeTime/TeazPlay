import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";

const digits = document.getElementById("digits") as HTMLDivElement;

function render(code: string | null) {
  digits.textContent = code ?? "····";
}

void listen<string | null>("access-code", (e) => render(e.payload));
invoke<string | null>("get_access_code").then(render);
