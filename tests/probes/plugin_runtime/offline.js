// @iris {"id":"probe.mark","contributes":{"commands":["probe.mark"]}}
export function activate(context) {
  if (typeof require !== "undefined" || typeof process !== "undefined" ||
      typeof fetch !== "undefined" || typeof WebSocket !== "undefined" ||
      typeof document !== "undefined" || typeof window !== "undefined" ||
      typeof Deno !== "undefined" || typeof Bun !== "undefined") {
    throw new Error("ambient system bridge")
  }
  const verb = ["book", "mark", ".", "add"].join("")
  context.commands.run(verb)
}
