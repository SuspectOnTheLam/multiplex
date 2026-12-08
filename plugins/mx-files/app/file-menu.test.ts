import { describe, expect, it } from "vitest";
import { absolutePath } from "./file-menu.js";

describe("absolutePath", () => {
  it("joins a relative path onto a POSIX workspace root", () => {
    expect(absolutePath("/repo", "src/a.ts")).toBe("/repo/src/a.ts");
    expect(absolutePath("/repo/", "src/a.ts")).toBe("/repo/src/a.ts");
    expect(absolutePath("/repo/", "")).toBe("/repo");
    expect(absolutePath("/", "a.ts")).toBe("/a.ts");
  });

  it("uses backslashes under a Windows workspace root", () => {
    expect(absolutePath("C:\\repo", "src/a.ts")).toBe("C:\\repo\\src\\a.ts");
    expect(absolutePath("C:\\repo\\", "")).toBe("C:\\repo");
    expect(absolutePath("C:\\", "a.ts")).toBe("C:\\a.ts");
    expect(absolutePath("C:\\", "")).toBe("C:\\");
    expect(absolutePath("\\\\server\\share", "a/b.ts")).toBe(
      "\\\\server\\share\\a\\b.ts",
    );
  });
});
