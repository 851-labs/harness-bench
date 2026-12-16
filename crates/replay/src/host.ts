// Bun runs the pinned ADEMark server. Control traffic stays on stdin/stdout.
import { startReplayServer } from "./replay/server";

const replay = startReplayServer({ port: 0, sessionsDir: "sessions" });
console.log(JSON.stringify({ port: replay.port, bun: Bun.version }));
try {
  for await (const line of console) {
    if (!line.trim()) continue;
    if (line.trim() !== "take") throw new Error("unexpected replay command");
    console.log(JSON.stringify(replay.stats()));
    replay.resetStats();
  }
} finally {
  replay.stop();
}
