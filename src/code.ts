import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";

const digits = document.getElementById("digits") as HTMLDivElement;

/** One box per digit; placeholder dots until the code is known. */
function render(code: string | null) {
  const chars = Array.from(code ?? "····");
  digits.replaceChildren(
    ...chars.map((c) => {
      const box = document.createElement("span");
      box.textContent = c;
      return box;
    }),
  );
}

render(null);

void listen<string | null>("access-code", (e) => render(e.payload));
invoke<string | null>("get_access_code").then(render);
