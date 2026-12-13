import { readFileSync } from "node:fs";
import { describe, expect, it } from "vitest";

// Vitest mocks CSS imports. Check the actual files served by both entries.
const read = (file) => readFileSync(new URL(file, import.meta.url), "utf8");
const shared = read("./src/shared.css");
const main = read("./src/styles.css");

describe("prewarmed recording bar", () => {
  it("uses the shared sheet without loading the rest of the app", () => {
    const entry = read("./src/recbar-main.tsx");
    expect(main).toMatch(/^@import ["']\.\/shared\.css["'];/);
    expect(entry).toContain("./shared.css");
    expect(entry + read("./recbar.html")).not.toContain("styles.css");
    for (const selector of [/\.app\s*\{/, /\.editor-canvas\s*\{/, /\.selector\s*\{/]) {
      expect(main).toMatch(selector);
      expect(shared).not.toMatch(selector);
    }
  });

  it("keeps all recording controls and their theme variables together", () => {
    expect(main).not.toMatch(/\.recbar\b/);
    expect(shared).toContain(".recbar-preset:focus");
    expect(shared).toContain("@keyframes recbar-pulse");
    const referenced = [...shared.matchAll(/var\((--[\w-]+)/g)].map((match) => match[1]);
    for (const name of new Set(referenced)) expect(shared).toContain(name + ":");
  });
});
