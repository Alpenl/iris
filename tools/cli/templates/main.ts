// @iris {"id":"demo.mark","contributes":{"commands":["demo.mark"]}}
export function activate(context: Context) {
  context.commands.run("bookmark.add");
}

type Context = {
  commands: { run(action: "bookmark.add"): void };
};
