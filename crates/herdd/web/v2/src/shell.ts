// Pure helpers of the frame, the command bar and the Floor's six-hour strips: no React, no
// calls, so bun test reads them directly (shell.test.ts).

import type { TimelineRow } from "./types";

/** Consecutive buckets as runs: [first, count], in order. A turn of 40 minutes is one bar. */
export function runs(buckets: number[]): [number, number][] {
  const out: [number, number][] = [];
  for (const i of [...buckets].sort((a, b) => a - b)) {
    const last = out[out.length - 1];
    if (last && i === last[0] + last[1]) last[1]++;
    else if (!last || i >= last[0] + last[1]) out.push([i, 1]);
  }
  return out;
}

/** A bucket's place on the strip, in percent from the left (its middle). */
export const bucketLeft = (i: number, n: number) => ((i + 0.5) / n) * 100;

/** What a strip says, for its label and the panel's legend. */
export function stripWords(row: TimelineRow | undefined, n: number, bucketS: number): string {
  if (!row) return "No timeline for this pane: herd records turns only for sessions it knows.";
  const hours = Math.round((n * bucketS) / 3600);
  const parts: string[] = [];
  parts.push(row.owner.length ? `${row.owner.length} ${row.owner.length === 1 ? "reply" : "replies"} from you` : "no reply from you");
  const mins = row.agent.length * Math.round(bucketS / 60);
  parts.push(row.agent.length ? `working in ${runs(row.agent).length} ${runs(row.agent).length === 1 ? "stretch" : "stretches"} (about ${mins < 60 ? mins + " min" : Math.round(mins / 6) / 10 + " h"})` : "no turn");
  if (row.nudge.length) parts.push(`${row.nudge.length} ${row.nudge.length === 1 ? "nudge" : "nudges"} from herd`);
  return `Last ${hours} hours: ${parts.join(", ")}.`;
}

/** How well `q` matches `text` as a fuzzy subsequence, or null when it does not. Higher is
 * better: whole words and starts of words count most, then letters next to each other. */
export function fuzzy(q: string, text: string): number | null {
  const query = q.trim().toLowerCase();
  if (!query) return 0;
  const t = text.toLowerCase();
  let score = 0;
  for (const word of query.split(/\s+/)) {
    const at = t.indexOf(word);
    if (at >= 0) {
      const start = at === 0 || /[^a-z0-9]/.test(t[at - 1]!);
      score += 10 * word.length + (start ? 8 : 0) + (at === 0 ? 4 : 0);
      continue;
    }
    // Letters in order, not side by side.
    let i = 0, run = 0, best = 0, got = 0;
    for (const ch of word) {
      const j = t.indexOf(ch, i);
      if (j < 0) return null;
      run = j === i && got ? run + 1 : 1;
      best = Math.max(best, run);
      got++;
      i = j + 1;
    }
    score += word.length + best * 2;
  }
  return score;
}
