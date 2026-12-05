import { defineConfig } from "vitest/config";

export default defineConfig({
  test: {
    name: "bb-plugin-mx-theme",
    include: ["**/*.test.ts"],
    exclude: ["dist/**", "node_modules/**"],
  },
});
