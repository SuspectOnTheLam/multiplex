import { defineWorkspaceTestConfig } from "../../vitest.shared.js";

export default defineWorkspaceTestConfig({
  test: {
    silent: "passed-only",
    name: "@multiplex/native",
    include: ["test/**/*.test.ts"],
    exclude: ["dist/**", "node_modules/**", "prebuilds/**"],
  },
});
