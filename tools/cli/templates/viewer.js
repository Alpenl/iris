// @iris {"id":"demo.viewer","name":"Text viewer","permissions":["read_selected_resource"],"contributes":{"viewers":[{"id":"blocks","extensions":["srt"],"intents":["view"]}]}}
export function open(view) {
  const text = view.resource.readText({ maxBytes: 16384 });
  const blocks = text.trim().replace(/\r\n?/g, "\n").split(/\n[ \t]*\n+/)
    .filter(Boolean);
  return view.ui.list(blocks, (block) => view.ui.text(block));
}
