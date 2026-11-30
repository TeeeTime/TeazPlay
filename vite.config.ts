import { defineConfig } from "vite";

// Multi-page app: one HTML entry per Tauri window.
export default defineConfig({
  clearScreen: false,
  server: {
    port: 1420,
    strictPort: true,
    watch: { ignored: ["**/src-tauri/**"] },
  },
  build: {
    target: "chrome120",
    rollupOptions: {
      input: {
        settings: "settings.html",
        viewer: "viewer.html",
        code: "code.html",
      },
    },
  },
});
