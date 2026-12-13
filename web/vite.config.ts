import react from "@vitejs/plugin-react";
import { defineConfig } from "vite";

const api = "http://127.0.0.1:8080";

export default defineConfig({
  base: "/dashboard/",
  plugins: [react()],
  server: {
    proxy: {
      "/assets/fonts": api,
      "/dashboard/v1": api,
      "/v1/payment_pages": api,
      "/checkout": api,
    },
  },
});
