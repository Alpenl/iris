// @iris {"id":"demo.mark","contributes":{"commands":["demo.mark"]}}
export function activate(context) {
  context.commands.run("bookmark.add");
}
