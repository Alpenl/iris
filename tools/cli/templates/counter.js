// @iris {"id":"demo.counter","name":"Session Counter","when":"media.active","contributes":{"commands":["demo.counter"]},"permissions":["read_state","notifications","ui_sidebar"]}
export function run(iris) {
  const count = iris.state.media.update("clicks", 0, (value) => value + 1);
  iris.ui.toast(`本次播放已计数 ${count} 次`);
  return count;
}

export function panel(ui, iris) {
  const count = iris.state.media.get("clicks", 0);
  return createElement(
    ui.Section,
    { title: "Session Counter" },
    createElement(ui.Text, {
      id: "counter.status",
      label: `Count: ${count}`,
    }),
    createElement(ui.Button, {
      id: "counter.increment",
      label: "Increment Counter",
      description: "Increment per-window media session counter",
      onClick: () => {
        run(iris);
      },
    }),
  );
}
