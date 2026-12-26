import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import {
  $accountStatus,
  $importing,
  openImportWindow,
} from "./store";
import { mboxAccount, mboxSource, noSourceAccount } from "./fixtures";
import { jobsStatus } from "../jobs/fixtures";
import { $jobs } from "../jobs/store";

const T0 = 1_700_000_000_000;
const owner = "sarah.chen@northlightstudio.example";

beforeEach(() => {
  $importing.set(false);
  $jobs.set(null);
  $accountStatus.set(null);
});

afterEach(() => {
  vi.useRealTimers();
});

function openAt(ms: number): void {
  vi.useFakeTimers();
  vi.setSystemTime(ms);
  openImportWindow();
}

describe("the importing atom's handoff to the job registry", () => {
  it("opens at the invocation and holds while the job slots are pristine", () => {
    openAt(T0);
    expect($importing.get()).toBe(true);

    // The import command has answered but neither backfill slot has
    // reported: the loader must keep covering the pipeline.
    $jobs.set(jobsStatus());
    expect($importing.get()).toBe(true);

    // One report is not a handoff — the other slot still says nothing.
    $jobs.set(
      jobsStatus({
        extraction_backfill: {
          phase: "running",
          processed: 10,
          total: 100,
          updatedAtUnixMs: T0 + 1,
        },
      }),
    );
    expect($importing.get()).toBe(true);

    // Both slots have reported: the registry narrates from here.
    $jobs.set(
      jobsStatus({
        extraction_backfill: {
          phase: "running",
          processed: 10,
          total: 100,
          updatedAtUnixMs: T0 + 1,
        },
        embedding_backfill: {
          phase: "running",
          processed: 0,
          total: 100,
          updatedAtUnixMs: T0 + 1,
        },
      }),
    );
    expect($importing.get()).toBe(false);
  });

  it("never accepts a swapped-out import's slot stamps as the handoff", () => {
    // A complete store before the swap: both slots carry terminal
    // stamps from the previous import.
    vi.useFakeTimers();
    vi.setSystemTime(T0 - 1_000);
    $jobs.set(
      jobsStatus({
        extraction_backfill: {
          phase: "done",
          processed: 5,
          total: 5,
          updatedAtUnixMs: T0 - 1_000,
        },
        embedding_backfill: {
          phase: "done",
          processed: 5,
          total: 5,
          updatedAtUnixMs: T0 - 1_000,
        },
      }),
    );

    // The new import starts; the old stamps are stale now.
    vi.setSystemTime(T0);
    openImportWindow();
    expect($importing.get()).toBe(true);

    $jobs.set(
      jobsStatus({
        extraction_backfill: {
          phase: "done",
          processed: 5,
          total: 5,
          updatedAtUnixMs: T0 - 1_000,
        },
        embedding_backfill: {
          phase: "done",
          processed: 5,
          total: 5,
          updatedAtUnixMs: T0 - 1_000,
        },
      }),
    );
    expect($importing.get()).toBe(true);

    // Fresh reports for the new import satisfy the handoff.
    $jobs.set(
      jobsStatus({
        extraction_backfill: {
          phase: "running",
          processed: 1,
          total: 9,
          updatedAtUnixMs: T0 + 1,
        },
        embedding_backfill: {
          phase: "running",
          processed: 0,
          total: 9,
          updatedAtUnixMs: T0 + 1,
        },
      }),
    );
    expect($importing.get()).toBe(false);
  });

  it("never accepts a running slot stamped before the import as the handoff", () => {
    // The loops keep running across a source replacement, so a running
    // event emitted before this import began is a leftover — fresh
    // phase or not.
    vi.useFakeTimers();
    vi.setSystemTime(T0 - 1_000);
    $jobs.set(
      jobsStatus({
        extraction_backfill: {
          phase: "running",
          processed: 3,
          total: 9,
          updatedAtUnixMs: T0 - 1_000,
        },
      }),
    );

    vi.setSystemTime(T0);
    openImportWindow();
    expect($importing.get()).toBe(true);

    $jobs.set(
      jobsStatus({
        extraction_backfill: {
          phase: "running",
          processed: 3,
          total: 9,
          updatedAtUnixMs: T0 - 1_000,
        },
      }),
    );
    expect($importing.get()).toBe(true);

    // Running reports stamped after the start satisfy the handoff.
    $jobs.set(
      jobsStatus({
        extraction_backfill: {
          phase: "running",
          processed: 4,
          total: 9,
          updatedAtUnixMs: T0 + 1,
        },
        embedding_backfill: {
          phase: "running",
          processed: 0,
          total: 9,
          updatedAtUnixMs: T0 + 1,
        },
      }),
    );
    expect($importing.get()).toBe(false);
  });

  it("closes on a job error so the red dot wins", () => {
    openAt(T0);
    $jobs.set(
      jobsStatus({
        embedding_backfill: {
          phase: "error",
          processed: 0,
          total: 0,
          updatedAtUnixMs: T0 + 1,
        },
      }),
    );
    expect($importing.get()).toBe(false);
  });

  it("holds across an account-status refresh that lands mid-import", () => {
    openAt(T0);
    $accountStatus.set(
      mboxAccount("Archive.mbox", { source: mboxSource("Archive.mbox", owner) }),
    );
    expect($importing.get()).toBe(true);
  });

  it("closes when the source is gone — nothing is left to narrate", () => {
    openAt(T0);
    $accountStatus.set(noSourceAccount());
    expect($importing.get()).toBe(false);
  });

  it("never opens on its own — a relaunch with a complete store resolves to rest", () => {
    $accountStatus.set(
      mboxAccount("Archive.mbox", { source: mboxSource("Archive.mbox", owner) }),
    );
    $jobs.set(jobsStatus());
    $jobs.set(
      jobsStatus({
        extraction_backfill: {
          phase: "done",
          processed: 9,
          total: 9,
          updatedAtUnixMs: 1,
        },
        embedding_backfill: {
          phase: "done",
          processed: 9,
          total: 9,
          updatedAtUnixMs: 1,
        },
      }),
    );
    expect($importing.get()).toBe(false);
  });
});
