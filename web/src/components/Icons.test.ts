/// <reference types="node" />
import { readFileSync } from "node:fs";
import { join } from "node:path";
import { describe, expect, it } from "vitest";

// Two branches each drew a television and named it TvIcon; the merge left the file with that name twice
// and the web build stopped. A doubled export is a parse error, so the check reads the text: it is the
// only thing here that sees a name declared twice in one file.
const DECLARED = /^[ \t]*export\s+(?:declare\s+)?(?:async\s+)?(?:function\*?|const|let|var|class|type|interface|enum)\s+([A-Za-z0-9_$]+)/gm;

describe("Icons.tsx", () => {
  it("exports every name once", () => {
    const source = readFileSync(join(process.cwd(), "src/components/Icons.tsx"), "utf8");
    const counts = new Map<string, number>();
    for (const m of source.matchAll(DECLARED)) {
      const name = m[1]!;
      counts.set(name, (counts.get(name) ?? 0) + 1);
    }
    const doubled = [...counts].filter(([, n]) => n > 1).map(([name, n]) => `${name} declared ${n} times`);
    expect(doubled).toEqual([]);
  });
});
