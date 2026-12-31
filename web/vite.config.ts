import react from "@vitejs/plugin-react";
import { defineConfig } from "vitest/config";

export default defineConfig({
  plugins: [react()],
  base: "/",
  build: {
    outDir: "dist",
    emptyOutDir: true,
    sourcemap: false,
  },
  server: {
    proxy: {
      "/api/ws": {
        target: "http://127.0.0.1:8787",
        ws: true,
      },
      "/api": {
        target: "http://127.0.0.1:8787",
      },
      "/dl": {
        target: "http://127.0.0.1:8787",
      },
    },
  },
  test: {
    environment: "happy-dom",
    setupFiles: "./src/__tests__/setup.ts",
    globals: true,
  },
});
