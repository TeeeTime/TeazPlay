import { defineConfig } from "vite";

// Multi-page app: one HTML entry per Tauri window. The pages live in src/, which
// is the Vite root, so they still build to dist/<name>.html as Tauri expects.
export default defineConfig({
  root: "src",
  clearScreen: false,
  server: {
    port: 1420,
    strictPort: true,
    watch: { ignored: ["**/src-tauri/**"] },
  },
  build: {
    target: "chrome120",
    // Relative to the Vite root (src/).
    outDir: "../dist",
    emptyOutDir: true,
    rollupOptions: {
      input: {
        settings: "settings.html",
        viewer: "viewer.html",
        code: "code.html",
      },
    },
  },
});
