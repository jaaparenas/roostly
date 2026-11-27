// Puente opencode → roostly.
//
// Instalación:
//   mkdir -p ~/.config/opencode/plugins
//   cp integrations/opencode/roostly-status.js ~/.config/opencode/plugins/
//
// opencode hereda el entorno del shell, así que ROOSTLY_SESSION_ID y
// ROOSTLY_SOCKET solo existen cuando se lanzó dentro de roostly.

import { spawn } from "node:child_process";

const seenMessages = new Set();

function notify(args) {
  const session = process.env.ROOSTLY_SESSION_ID || process.env.RUSTTERM_SESSION_ID;
  const socket = process.env.ROOSTLY_SOCKET || process.env.RUSTTERM_SOCKET;
  if (!session || !socket) return;
  try {
    const child = spawn(
      process.env.ROOSTLY_NOTIFY || process.env.RUSTTERM_NOTIFY || "roostly-notify",
      args,
      {
        stdio: "ignore",
        detached: true,
      },
    );
    child.unref();
  } catch {
    // Nunca romper el turno del agente por un fallo del helper.
  }
}

function remember(id) {
  if (seenMessages.has(id)) return false;
  seenMessages.add(id);
  if (seenMessages.size > 500) {
    const first = seenMessages.values().next().value;
    seenMessages.delete(first);
  }
  return true;
}

function tokenCount(value) {
  return Number.isFinite(value) && value > 0 ? Math.trunc(value) : 0;
}

export const RoostlyStatus = async () => ({
  event: async ({ event }) => {
    if (!event || !event.type) return;
    const props = event.properties || {};

    switch (event.type) {
      case "permission.asked":
        notify([
          "attention",
          "--kind",
          "confirmation",
          "--message",
          "opencode needs permission",
        ]);
        break;

      case "permission.replied":
        notify(["clear"]);
        break;

      case "question.asked":
        notify([
          "attention",
          "--kind",
          "input",
          "--message",
          typeof props.question === "string"
            ? props.question
            : "opencode needs your input",
        ]);
        break;

      case "question.replied":
      case "question.rejected":
        notify(["clear"]);
        break;

      case "session.idle":
        notify(["activity", "--state", "done"]);
        break;

      case "session.error":
        notify([
          "attention",
          "--kind",
          "error",
          "--message",
          "opencode reported an error",
        ]);
        break;

      case "message.updated": {
        const info = props.info || {};
        if (info.role !== "assistant" || !info.id || !info.time?.completed) break;
        if (!remember(info.id)) break;
        const tokens = info.tokens || {};
        const input = tokenCount(tokens.input);
        const output = tokenCount(tokens.output);
        if (input === 0 && output === 0) break;
        const args = ["usage", "--input", String(input), "--output", String(output)];
        if (typeof info.modelID === "string" && info.modelID) {
          args.push("--model", info.modelID);
        }
        notify(args);
        break;
      }
    }
  },
});
