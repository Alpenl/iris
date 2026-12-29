// Viewer experiment 1. Wire examples only. The host validates grants and ranges.
export type ViewerInput = { request_id: string; size: string; offset: string; blob: string; len: number; locator?: string | null };
export type ViewerResult =
  | { kind: "read"; offset: string; len: number }
  | { kind: "display"; title: string; text: string; locator: string; previous?: string | null; next?: string | null };
export type ViewerCommand = { command: "viewer_result"; request_id: string; result: ViewerResult };
