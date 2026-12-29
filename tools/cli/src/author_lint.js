// Bundled with iris-cli. Only Deno's parser sees the submitted source.
// Extract literals from the documented panel example for the configuration
// validator. Expressions, spreads and duplicate attributes are not literals.
function panel(node) {
  const fn = node.body[0]?.declaration;
  if (
    node.body[0]?.type !== "ExportNamedDeclaration" ||
    fn?.type !== "FunctionDeclaration" || fn.id?.name !== "panel" ||
    fn.body.body.length !== 1 ||
    fn.body.body[0].type !== "ReturnStatement"
  ) return null;
  const props = fn.body.body[0].argument?.properties;
  if (!props || props.length !== 2 || props.some((p) => p.computed)) {
    return null;
  }
  const layout = props.find((p) => p.key?.name === "layout")?.value;
  const buttonValue = props.find((p) => p.key?.name === "button")?.value;
  const jsx = buttonValue?.openingElement;
  const compiled = buttonValue?.type === "CallExpression" &&
    buttonValue.callee.name === "createElement" &&
    buttonValue.arguments.length === 2 && buttonValue.arguments;
  const name = jsx?.name ?? compiled?.[0];
  const attributes = jsx?.attributes ?? compiled?.[1]?.properties;
  if (
    layout?.type !== "ArrayExpression" || (jsx && !jsx.selfClosing) ||
    name?.object?.name !== "ui" ||
    name.property?.name !== "Button" || !attributes
  ) return null;
  const button = { role: "button" };
  for (const attr of attributes) {
    const key = attr.name?.name ?? attr.key?.name;
    if (
      attr.computed || !["id", "label", "command"].includes(key) ||
      Object.hasOwn(button, key) || typeof attr.value?.value !== "string"
    ) return null;
    button[key] = attr.value.value;
  }
  return { layout: layout.elements.map((e) => e?.value), button };
}

export default {
  name: "iris",
  rules: {
    starter: {
      create(context) {
        function reject(node) {
          context.report({ node, message: "unsupported starter capability" });
        }
        return {
          Program(node) {
            // Keep the data stream separate from deno lint --json. The CLI
            // requires one record even if a directive disables linting.
            const ui = context.filename.endsWith("x") ||
              context.filename.endsWith("output.js");
            console.error(JSON.stringify({ panel: ui ? panel(node) : null }));
          },
          ImportDeclaration: reject,
          ImportExpression: reject,
          ExportAllDeclaration: reject,
          ExportNamedDeclaration(node) {
            if (node.source) reject(node);
          },
          TSImportType: reject,
          TSImportEqualsDeclaration: reject,
          Identifier(node) {
            if (
              [
                "Deno",
                "process",
                "globalThis",
                "require",
                "eval",
                "Function",
                "fetch",
                "WebSocket",
                "Worker",
              ].includes(node.name)
            ) reject(node);
          },
          CallExpression(node) {
            if (
              node.callee.property?.name === "run" &&
              node.callee.object?.property?.name === "commands" &&
              (node.arguments.length !== 1 ||
                node.arguments[0].value !== "bookmark.add")
            ) reject(node);
          },
        };
      },
    },
  },
};
