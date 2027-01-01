// Viewer experiment 1. Wire examples only. The host validates grants and ranges.
export type ViewerInput = { request_id: string; size: string; offset: string; blob: string; len: number; locator?: string | null };
export type ViewerResult =
  | { kind: "read"; offset: string; len: number }
  | { kind: "display"; title: string; text: string; locator: string; previous?: string | null; next?: string | null };
export type ViewerCommand = { command: "viewer_result"; request_id: string; result: ViewerResult };

// Experimental script viewer. A fresh read-only context is granted for one open(view).
export type ScriptViewerNode = { readonly viewerNode: unique symbol };
export type ScriptViewerContext = {
  readonly resource: { readText(options?: { maxBytes?: number }): string };
  readonly ui: {
    text(value: string): ScriptViewerNode;
    list<T>(items: T[], render: (item: T, index: number) => ScriptViewerNode): ScriptViewerNode;
  };
};
export type ScriptViewerPage = string | ScriptViewerNode
  | { title?: string; body: string }
  | { title?: string; blocks: { kind?: string; text: string }[] };
