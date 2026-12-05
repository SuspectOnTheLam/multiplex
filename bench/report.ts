#!/usr/bin/env node
// Markdown report from one or more JSONL result files (headless and/or windowed):
// per metric x dataset, median / p95 / IQR / n per contestant, and the ratio
// mx / bb (median over median) with a 95% bootstrap CI. Warm-up lines are skipped.
//
//   node report.ts results/headless-….jsonl [more.jsonl] [--out report.md] [--subject mx] [--base bb]
import { writeFileSync } from "node:fs";
import { basename } from "node:path";
import { fileURLToPath } from "node:url";
import {
  parseArgs,
  ratioCI,
  readResults,
  stats,
  type Result,
} from "./lib/common.ts";

const HIGHER_IS_BETTER = (metric: string, unit: string) =>
  unit === "MB/s" || /throughput/i.test(metric);
const fmt = (x: number, unit = "") =>
  (!Number.isFinite(x)
    ? "–"
    : Math.abs(x) >= 100
      ? x.toFixed(0)
      : Math.abs(x) >= 10
        ? x.toFixed(1)
        : x.toFixed(2)) + (unit && Number.isFinite(x) ? ` ${unit}` : "");

export function renderReport(
  rows: Result[],
  o: { subject?: string; base?: string; title?: string } = {},
): string {
  const subject = o.subject ?? "mx",
    base = o.base ?? "bb";
  const measured = rows.filter((r) => !r.warmup);
  const contestants = [...new Set(measured.map((r) => r.contestant))].sort(
    (a, b) => (a === subject ? -1 : b === subject ? 1 : a.localeCompare(b)),
  );
  const out: string[] = [];
  out.push(`# ${o.title ?? "Benchmark report"}: ${subject} vs ${base}`, "");
  const runs = [...new Set(rows.map((r) => r.run))];
  const env = measured.map((r) => r.env as any).filter(Boolean);
  const loads = env.map((e) => e.load1).filter(Number.isFinite);
  const ls = stats(loads);
  out.push(
    `- Runs: ${runs.join(", ")} (${[...new Set(rows.map((r) => r.tier))].join(", ")} tier)`,
  );
  if (env[0])
    out.push(
      `- Host: ${env[0].host}, macOS ${env[0].macos}; load1 median ${fmt(ls.median)} (max ${fmt(ls.max)}); noisy lines ${env.filter((e) => e.noisy).length}/${env.length}`,
    );
  for (const c of contestants) {
    const b = measured.find((r) => r.contestant === c)?.build ?? {};
    out.push(
      `- \`${c}\`: ${Object.entries(b)
        .map(([k, v]) => `${k} ${v}`)
        .join(", ")}`,
    );
  }
  const fromOf = (c: string) =>
    String(
      (measured.find((r) => r.contestant === c)?.build as any)?.from ?? "",
    );
  const nodeOf = (c: string) =>
    String(
      (measured.find((r) => r.contestant === c)?.build as any)?.node ??
        "bundled with Electron",
    );
  if (fromOf(subject) && fromOf(base) && fromOf(subject) !== fromOf(base)) {
    out.push(
      `- Note: \`${subject}\` runs from a ${fromOf(subject)} (Node ${nodeOf(subject)}) and \`${base}\` from a ${fromOf(base)} (Node ${nodeOf(base)}). Runtime metrics then also compare Node versions, and M13.app_mb is not comparable (dist folders vs a whole app). For like-for-like runs use a packaged ${subject} app (BENCH_MX_HEADLESS=app) or add \`bb-src\` on the same Node.`,
    );
  }
  out.push(
    "",
    `Ratio = median(${subject}) / median(${base}); 95% CI by bootstrap. "faster"/"slower" (or "less"/"more") only when the CI excludes 1; otherwise "same". Lower is better except throughput.`,
    "",
  );

  const keys = new Map<string, Result[]>();
  for (const r of measured) {
    if (r.value === null) continue;
    const k = `${r.metric}\u0000${r.dataset}`;
    (keys.get(k) ?? keys.set(k, []).get(k)!).push(r);
  }
  const header = [
    "metric",
    "dataset",
    ...contestants.map((c) => `${c} median (p95, n)`),
    `${subject}/${base}`,
    "95% CI",
    "verdict",
  ];
  out.push(
    `| ${header.join(" | ")} |`,
    `|${header.map(() => "---").join("|")}|`,
  );
  for (const [k, rs] of [...keys.entries()].sort(([a], [b]) =>
    a.localeCompare(b, "en", { numeric: true }),
  )) {
    const [metric, dataset] = k.split("\u0000");
    const unit = rs[0].unit;
    const vals = (c: string) =>
      rs.filter((r) => r.contestant === c).map((r) => r.value as number);
    const cells = contestants.map((c) => {
      const s = stats(vals(c));
      return s.n ? `${fmt(s.median, unit)} (${fmt(s.p95)}, ${s.n})` : "–";
    });
    let ratio = "–",
      ci = "–",
      verdict = "";
    const A = vals(subject),
      B = vals(base);
    if (A.length && B.length) {
      const r = ratioCI(A, B);
      ratio = Number.isFinite(r.ratio) ? r.ratio.toFixed(2) : "–";
      ci = Number.isFinite(r.lo)
        ? `${r.lo.toFixed(2)}–${r.hi.toFixed(2)}`
        : "n<2";
      const hib = HIGHER_IS_BETTER(metric, unit);
      const better =
        unit === "MB" || unit === "count"
          ? ["less", "more"]
          : ["faster", "slower"];
      if (Number.isFinite(r.lo))
        verdict =
          r.hi < 1
            ? hib
              ? better[1]
              : better[0]
            : r.lo > 1
              ? hib
                ? better[0]
                : better[1]
              : "same";
      else verdict = "n/a (1 sample)";
    }
    out.push(
      `| ${metric} | ${dataset} | ${cells.join(" | ")} | ${ratio} | ${ci} | ${verdict} |`,
    );
  }
  const agreement = quickOpenAgreement(measured, subject, base);
  if (agreement) {
    out.push(
      "",
      "## M9a top-10 agreement",
      "",
      `Per query, the ${subject} top 10 compared with the ${base} top 10 of the same iteration (warm pass).`,
      "",
      `- identical top 10 (same paths, same order): ${agreement.identical} / ${agreement.total}`,
      `- same set of paths, any order: ${agreement.sameSet} / ${agreement.total}`,
      `- mean overlap: ${(agreement.meanOverlap * 100).toFixed(1)}% of the longer list`,
    );
    if (agreement.examples.length)
      out.push(
        `- first differing queries: ${agreement.examples.map((q) => `\`${q}\``).join(", ")}`,
      );
  }
  const errs = measured.filter((r) => r.error);
  if (errs.length) {
    out.push("", "## Errors", "");
    const seen = new Set<string>();
    for (const r of errs) {
      const first = String(r.error).split("\n")[0].slice(0, 300);
      const k = `${r.contestant} ${r.metric} ${first}`;
      if (seen.has(k)) continue;
      seen.add(k);
      out.push(`- \`${r.contestant}\` ${r.metric} (${r.dataset}): ${first}`);
    }
  }
  out.push("");
  return out.join("\n");
}

function quickOpenAgreement(
  rows: Result[],
  subject: string,
  base: string,
): {
  total: number;
  identical: number;
  sameSet: number;
  meanOverlap: number;
  examples: string[];
} | null {
  const tops = (c: string) =>
    rows
      .filter(
        (r) =>
          r.contestant === c &&
          r.metric === "M9a.warm.p95_ms" &&
          r.extra?.top10 &&
          typeof r.extra.top10 === "object",
      )
      .map((r) => ({
        it: r.iteration,
        top: r.extra!.top10 as Record<string, string[]>,
      }));
  const mine = tops(subject),
    theirs = tops(base);
  if (!mine.length || !theirs.length) return null;
  let total = 0,
    identical = 0,
    sameSet = 0,
    overlap = 0;
  const examples: string[] = [];
  for (const m of mine) {
    const b = theirs.find((t) => t.it === m.it) ?? theirs[0];
    for (const [q, a] of Object.entries(m.top)) {
      const other = b.top[q];
      if (!other) continue;
      total++;
      const same = a.length === other.length && a.every((p, i) => p === other[i]);
      if (same) identical++;
      const set = new Set(other);
      const common = a.filter((p) => set.has(p)).length;
      overlap += Math.max(a.length, other.length) ? common / Math.max(a.length, other.length) : 1;
      if (common === a.length && a.length === other.length) sameSet++;
      if (!same && examples.length < 5 && !examples.includes(q)) examples.push(q);
    }
  }
  return total
    ? { total, identical, sameSet, meanOverlap: overlap / total, examples }
    : null;
}

/** write <jsonl minus .jsonl>.md next to the results and return its path */
export function writeReport(
  jsonl: string | string[],
  outFile?: string,
  o: { subject?: string; base?: string } = {},
): string {
  const files = Array.isArray(jsonl) ? jsonl : [jsonl];
  const rows = files.flatMap((f) => readResults(f));
  const md = renderReport(rows, {
    ...o,
    title: basename(files[0]).replace(/\.jsonl$/, ""),
  });
  const out = outFile ?? files[0].replace(/\.jsonl$/, "") + ".md";
  writeFileSync(out, md);
  return out;
}

if (process.argv[1] && fileURLToPath(import.meta.url) === process.argv[1]) {
  const { cmd, opts, rest } = parseArgs(process.argv.slice(2));
  const files = [cmd, ...rest].filter(Boolean);
  if (!files.length) {
    console.error(
      "usage: node report.ts <results.jsonl> [more.jsonl] [--out report.md] [--subject mx] [--base bb]",
    );
    process.exit(2);
  }
  const out = writeReport(files, opts.out ? String(opts.out) : undefined, {
    subject: opts.subject as string | undefined,
    base: opts.base as string | undefined,
  });
  console.log(out);
}
