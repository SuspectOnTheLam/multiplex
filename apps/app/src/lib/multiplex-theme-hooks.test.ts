import { readFileSync } from "node:fs";
import { describe, expect, it } from "vitest";
import { CHROME_SECTION_LABEL_CLASS } from "@bb/shared-ui/chrome-style-tokens";
import { PAST_ROW_DIM_CLASS_NAME } from "@/components/thread/timeline/ThreadTimelineRows";

function source(path: string): string {
  return readFileSync(new URL(path, import.meta.url), "utf8");
}

describe("Multiplex theme hooks", () => {
  it("fall back to bb's own values when a theme leaves them unset", () => {
    expect(PAST_ROW_DIM_CLASS_NAME).toBe(
      "opacity-[var(--mx-past-row-opacity,0.4)]",
    );
    expect(CHROME_SECTION_LABEL_CLASS).toContain(
      "text-subtle-foreground/[var(--mx-faded-text-opacity,75%)]",
    );
    expect(source("../components/ui/markdown-preview.tsx")).toContain(
      "text-[color:var(--mx-markdown-link,currentColor)]",
    );
    const settings = source(
      "../../../../packages/shared-ui/src/components/ui/settings-section.tsx",
    );
    expect(settings).not.toContain("text-subtle-foreground/75");
    expect(settings).toContain(
      "text-subtle-foreground/[var(--mx-faded-text-opacity,75%)]",
    );
    for (const path of [
      "../components/sidebar/SidebarChrome.tsx",
      "../components/secondary-panel/ThreadSecondaryPanel.tsx",
      "../views/RootComposeSecondaryContent.tsx",
    ]) {
      expect(source(path)).toContain(
        "shadow-[inset_0_-1px_0_var(--mx-strip-hairline,transparent)]",
      );
    }
    expect(source("../views/RootComposeSecondaryContent.tsx")).toContain(
      "bg-[var(--mx-home-strip,transparent)]",
    );
  });
});
