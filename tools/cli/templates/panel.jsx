/** @jsx createElement */
export function panel(ui) {
  return {
    layout: ["restore", "mark", "close"],
    button: <ui.Button id="mark" label="标记片段" command="bookmark.add" />,
  };
}
