import type { MlxStatus } from "./store";

export const readyStatus: MlxStatus = {
  ready: true,
  baseUrl: "http://127.0.0.1:8787",
  phase: "ready",
  detail: "",
};

export const startingStatus: MlxStatus = {
  ready: false,
  baseUrl: null,
  phase: "starting",
  detail: "Loading model…",
};

export const failedStatus: MlxStatus = {
  ready: false,
  baseUrl: null,
  phase: "failed",
  detail: "boom",
};
