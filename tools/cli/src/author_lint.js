// Bundled with iris-cli. Only Deno's parser sees the submitted source.
// Extract literals from classic starter panels and validate general JSX/TSX
// control trees without executing author code.
const ALLOWED_COMMANDS = [
  "bookmark.add",
  "playback.toggle",
  "playback.play",
  "playback.pause",
  "playback.seek",
];

const FORBIDDEN_GLOBALS = [
  "Deno",
  "process",
  "globalThis",
  "window",
  "self",
  "require",
  "eval",
  "Function",
  "fetch",
  "WebSocket",
  "Worker",
  "Proxy",
  "Reflect",
  "SharedArrayBuffer",
  "Atomics",
  "WebAssembly",
];

const FORBIDDEN_PROPERTIES = [
  "__proto__",
  "prototype",
  "constructor",
  "__defineGetter__",
  "__defineSetter__",
  "__lookupGetter__",
  "__lookupSetter__",
];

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

function isInteractiveTag(nameNode) {
  if (!nameNode) return false;
  if (nameNode.type === "JSXMemberExpression" || nameNode.type === "MemberExpression") {
    return nameNode.object?.name === "ui" &&
      ["Button", "Toggle"].includes(nameNode.property?.name);
  }
  if (nameNode.type === "JSXIdentifier" || nameNode.type === "Identifier") {
    return ["button", "toggle"].includes(nameNode.name);
  }
  if (nameNode.type === "Literal") {
    return ["button", "toggle"].includes(nameNode.value);
  }
  return false;
}

function propValueNode(attr) {
  if (attr.type === "JSXAttribute") {
    if (!attr.value) return null;
    if (attr.value.type === "JSXExpressionContainer") return attr.value.expression;
    return attr.value;
  }
  return attr.value ?? null;
}

function literalString(expr) {
  if (!expr) return undefined;
  if (expr.type === "Literal" && typeof expr.value === "string") return expr.value;
  if (
    expr.type === "TemplateLiteral" &&
    expr.expressions.length === 0 &&
    expr.quasis.length === 1
  ) {
    return expr.quasis[0].value?.cooked ?? expr.quasis[0].value?.raw;
  }
  return undefined;
}

function inspectJsxPanel(node) {
  let hasPanel = false;
  const issues = [];

  for (const item of node.body ?? []) {
    if (item.type === "ExportNamedDeclaration") {
      if (item.declaration?.type === "FunctionDeclaration" && item.declaration.id?.name === "panel") {
        hasPanel = true;
      }
      if (item.declaration?.type === "VariableDeclaration") {
        for (const decl of item.declaration.declarations ?? []) {
          if (decl.id?.name === "panel") hasPanel = true;
        }
      }
      for (const spec of item.specifiers ?? []) {
        if (spec.exported?.name === "panel") hasPanel = true;
      }
    }
  }

  function checkControlAttrs(attrs, hasChildren) {
    if (!Array.isArray(attrs)) return;
    let hasLabelProp = false;
    let hasSpread = false;
    for (const attr of attrs) {
      if (attr.type === "JSXSpreadAttribute" || attr.type === "SpreadElement") {
        hasSpread = true;
        continue;
      }
      const key = attr.name?.name ?? attr.key?.name ?? attr.key?.value;
      const val = propValueNode(attr);
      if (key === "label" || key === "text") {
        hasLabelProp = true;
        const lit = literalString(val);
        if (lit !== undefined && lit.trim().length === 0) {
          issues.push({ field: "button.label", code: "IRIS-UI-002" });
        }
      }
      if (key === "command") {
        const lit = literalString(val);
        if (lit !== undefined && !ALLOWED_COMMANDS.includes(lit)) {
          issues.push({ field: "button.command", code: "IRIS-UI-003" });
        }
      }
    }
    if (!hasLabelProp && !hasChildren && !hasSpread) {
      issues.push({ field: "button.label", code: "IRIS-UI-002" });
    }
  }

  function walk(cur) {
    if (!cur || typeof cur !== "object") return;
    if (Array.isArray(cur)) {
      for (const entry of cur) walk(entry);
      return;
    }
    if (cur.type === "JSXElement" && isInteractiveTag(cur.openingElement?.name)) {
      const hasChildren = Array.isArray(cur.children) && cur.children.some((c) => {
        if (c.type === "JSXText") return c.value.trim().length > 0;
        return c.type === "JSXExpressionContainer" || c.type === "JSXElement";
      });
      checkControlAttrs(cur.openingElement.attributes, hasChildren);
    }
    if (
      cur.type === "CallExpression" &&
      cur.callee?.name === "createElement" &&
      cur.arguments?.length >= 2 &&
      isInteractiveTag(cur.arguments[0])
    ) {
      const propsArg = cur.arguments[1];
      const hasChildren = cur.arguments.length > 2;
      if (propsArg?.type === "ObjectExpression") {
        checkControlAttrs(propsArg.properties, hasChildren);
      } else if (propsArg?.type === "Literal" && propsArg.value === null && !hasChildren) {
        issues.push({ field: "button.label", code: "IRIS-UI-002" });
      }
    }
    for (const [k, v] of Object.entries(cur)) {
      if (k === "parent" || k === "range" || k === "loc") continue;
      if (v && typeof v === "object") walk(v);
    }
  }

  walk(node);
  return { has_panel: hasPanel, issues };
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
            const classic = ui ? panel(node) : null;
            const jsxPanel = ui && classic === null ? inspectJsxPanel(node) : null;
            console.error(JSON.stringify({ panel: classic, jsx_panel: jsxPanel }));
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
              FORBIDDEN_GLOBALS.includes(node.name) ||
              FORBIDDEN_PROPERTIES.includes(node.name)
            ) reject(node);
          },
          MemberExpression(node) {
            if (
              !node.computed &&
              FORBIDDEN_PROPERTIES.includes(node.property?.name)
            ) reject(node);
            if (node.computed) {
              const key = literalString(node.property);
              if (key !== undefined && FORBIDDEN_PROPERTIES.includes(key)) {
                reject(node);
              }
            }
          },
          Property(node) {
            const key = node.computed
              ? literalString(node.key)
              : (node.key?.name ?? literalString(node.key));
            if (key !== undefined && FORBIDDEN_PROPERTIES.includes(key)) {
              reject(node);
            }
          },
          CallExpression(node) {
            if (
              node.callee.property?.name === "run" &&
              node.callee.object?.property?.name === "commands"
            ) {
              const arg = node.arguments.length === 1
                ? literalString(node.arguments[0])
                : undefined;
              if (arg === undefined || !ALLOWED_COMMANDS.includes(arg)) {
                reject(node);
              }
            }
          },
        };
      },
    },
  },
};
