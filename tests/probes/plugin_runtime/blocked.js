// @iris {"id":"probe.mark","contributes":{"commands":["probe.mark"]}}
export function activate(context) {
  context.commands.run("bookmark.add")
  context.commands.run("unknown.command")
}
