// Generated wire examples only. These types add no runtime capabilities.
export type SeekCommand =
  | { command: "seek_absolute"; seconds: number }
  | { command: "seek_relative"; seconds: number }
  | { command: "seek_percent"; percent: number };
