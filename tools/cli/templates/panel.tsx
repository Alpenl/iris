/** @jsx createElement */
export function panel(ui: Controls) {
  return {
    layout: ["restore", "mark", "close"],
    button: <ui.Button id="mark" label="标记片段" command="bookmark.add" />,
  };
}

type Controls = {
  Button(
    props: { id: string; label: string; command: "bookmark.add" },
  ): unknown;
};

declare function createElement(...args: unknown[]): unknown;
