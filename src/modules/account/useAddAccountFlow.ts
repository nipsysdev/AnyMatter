import { useCallback, useEffect, useState } from "react";
import { useStore } from "@nanostores/react";
import { basename } from "@tauri-apps/api/path";
import { $jobs, findJob } from "../jobs/store";
import type { JobsStatus } from "../jobs/store";
import { openFullDiskAccessSettings } from "../ingest/store";
import { $ingestStatus } from "../ingest/store";
import type { IngestStatus } from "../ingest/store";
import { toError } from "../ipc";
import { formatCount, percent } from "@/lib/format";
import {
  $accountStatus,
  closeAccountDialog,
  type AccountDialogMode,
} from "./store";
import {
  accountErrorCode,
  checkAccess,
  chooseAppleMail,
  clearAccount,
  importMbox,
  onAccountProgress,
  relaunchApp,
  type AccountErrorCode,
  type AccountProgressEvent,
  type AccountSource,
  type SourceKind,
} from "./ipc";
import {
  ACCOUNT_CLOSE_CONDITION,
  closeConditionMet,
  progressFailure,
  type ProgressFailureCause,
} from "./closeCondition";

export const ACCESS_POLL_INTERVAL_MS = 1500;

export const CONNECTED_SCREEN_MS = 1200;

const MAIL_ABSENT_TITLE =
  "Apple Mail isn't set up on this Mac. Set it up first, or import a .mbox file instead.";

const GENERIC_ERROR_TITLE = "Something went wrong.";

const ERROR_COPY: Record<AccountErrorCode, string> = {
  source_exists: "Another source is already active.",
  store_unavailable: "The local archive isn't available. Try again.",
  source_store: "The local archive isn't available. Try again.",
  store_reset_failed: "The wipe didn't complete. Nothing was changed. Try again.",
  import_failed: "The import didn't complete. Try again.",
  import_not_mbox: "That isn't a mailbox file or an Apple Mail export.",
  import_read: "That file could not be read.",
  import_too_large: "That file is too large to import.",
  import_leading_garbage: "That file does not look like an .mbox export.",
  import_no_messages: "That file contains no messages.",
  import_superseded: "The source changed during the import. Try again.",
  import_store_inactive: "The local archive isn't available. Try again.",
  import_store: "Saving the import failed. Try again.",
  rollback_failed:
    "The import failed and its cleanup did not complete. Start over to wipe it.",
  clear_not_allowed: "This action isn't available from this window.",
};

export type Step =
  | { name: "choose" }
  | { name: "apple-access" }
  | { name: "mbox" }
  | {
      name: "progress";
      source: SourceKind;
      fileLabel: string | null;
      done: number;
      total: number;
    }
  | { name: "closed" }
  | {
      name: "error";
      source: SourceKind;
      code: AccountErrorCode | null;
      title: string;
      detail: string | null;
    };

const APPLE_MIRROR_ERROR_TITLE = "Syncing your mail failed. Try again.";

const APPLE_INGEST_ERROR_TITLES: Record<
  "error" | "needs_permission" | "unavailable",
  string
> = {
  error: "Reading your mail failed. Try again.",
  needs_permission:
    "AnyMatter lost Full Disk Access. Grant it again in System Settings.",
  unavailable: "Apple Mail isn't available right now. Try again.",
};

function progressFailureTitle(cause: ProgressFailureCause): string {
  if (cause.kind === "mirror_sync_failed") return APPLE_MIRROR_ERROR_TITLE;
  return APPLE_INGEST_ERROR_TITLES[cause.phase];
}

// The Apple Mail progress step never sits on a failed first pass: the
// error screen is derived from the live job/ingest stores, so it
// appears without a state transition and Try again returns into the
// same progress step it came from.
function appleProgressFailureView(
  jobs: JobsStatus | null,
  ingest: IngestStatus | null,
): Step | null {
  const failure = progressFailure({
    importDone: false,
    mirrorSync: findJob(jobs, "mirror_sync"),
    embedding: null,
    ingestPhase: ingest?.phase ?? null,
    ingestMessageCount: ingest?.messageCount ?? null,
  });
  if (failure === null) return null;
  return {
    name: "error",
    source: "apple",
    code: null,
    title: progressFailureTitle(failure),
    detail: null,
  };
}

function progressLine(
  source: SourceKind,
  done: number,
  total: number,
  ingestMessageCount: number | null,
): string {
  if (source === "mbox") {
    return `${formatCount(done)} of ${formatCount(total)} messages`;
  }
  if (ingestMessageCount === null) {
    return "Counting your mail...";
  }
  return `${formatCount(ingestMessageCount)} messages`;
}

function appleIngestMessageCount(
  ingest: IngestStatus | null,
): number | null {
  if (
    ingest === null ||
    ingest.phase === "off" ||
    ingest.phase === "needs_permission"
  ) {
    return null;
  }
  return ingest.messageCount;
}

export function sourceName(source: SourceKind | null): string {
  if (source === "apple") return "Apple Mail";
  if (source === "mbox") return "a .mbox file";
  return "your chosen source";
}

function errorStep(source: SourceKind, cause: unknown): Step {
  const code = accountErrorCode(cause);
  if (code === null) {
    return {
      name: "error",
      source,
      code: null,
      title: GENERIC_ERROR_TITLE,
      detail: toError(cause),
    };
  }
  return {
    name: "error",
    source,
    code,
    title: ERROR_COPY[code],
    detail: null,
  };
}

export type AddAccountFlow = {
  step: Step;
  view: Step;
  selection: SourceKind | null;
  swapTarget: SourceKind | null;
  currentSource: AccountSource | null;
  closable: boolean;
  closeReady: boolean;
  progressLineText: string | null;
  progressPercent: number | undefined;
  choose: (source: SourceKind) => void;
  continueFromChoose: () => void;
  confirmSwap: () => void;
  cancelSwap: () => void;
  registerSourceAndOpenSettings: () => void;
  importFile: (path: string) => void;
  relaunchInstead: () => void;
  retryFromError: () => void;
  startOver: () => void;
  backToChoose: () => void;
  close: () => void;
};

export function useAddAccountFlow(
  mode: AccountDialogMode,
): AddAccountFlow {
  const [step, setStep] = useState<Step>({ name: "choose" });
  const [selection, setSelection] = useState<SourceKind | null>(null);
  const [swapTarget, setSwapTarget] = useState<SourceKind | null>(null);
  const [importDone, setImportDone] = useState(false);
  const account = useStore($accountStatus);
  const ingest = useStore($ingestStatus);
  const jobs = useStore($jobs);
  const currentSource = account?.source ?? null;
  const closable = mode === "switcher";

  const startApple = useCallback(() => {
    void chooseAppleMail()
      .then((status) => {
        $accountStatus.set(status);
        setStep({ name: "progress", source: "apple", fileLabel: null, done: 0, total: 0 });
      })
      .catch((cause: unknown) => {
        setStep(errorStep("apple", cause));
      });
  }, []);

  const enterSource = useCallback(
    (source: SourceKind) => {
      if (source === "mbox") {
        setStep({ name: "mbox" });
        return;
      }
      void checkAccess()
        .then(({ access }) => {
          if (access === "granted") {
            startApple();
          } else if (access === "mail_absent") {
            setStep({
              name: "error",
              source: "apple",
              code: null,
              title: MAIL_ABSENT_TITLE,
              detail: null,
            });
          } else {
            setStep({ name: "apple-access" });
          }
        })
        .catch((cause: unknown) => {
          setStep(errorStep("apple", cause));
        });
    },
    [startApple],
  );

  const importFile = useCallback((path: string) => {
    void basename(path)
      .then((fileLabel) => {
        setStep({ name: "progress", source: "mbox", fileLabel, done: 0, total: 0 });
        return importMbox(path);
      })
      .then((status) => {
        $accountStatus.set(status);
        setImportDone(true);
      })
      .catch((cause: unknown) => {
        setStep(errorStep("mbox", cause));
      });
  }, []);

  // Closing works both ways: the host app drops the dialog on the atom,
  // and a standalone render unmounts the content through the "closed"
  // step.
  const close = useCallback(() => {
    if (!closable) return;
    closeAccountDialog();
    setStep({ name: "closed" });
  }, [closable]);

  const continueFromChoose = useCallback(() => {
    if (selection === null) return;
    if (closable && currentSource !== null) {
      if (currentSource.kind === selection) {
        close();
        return;
      }
      setSwapTarget(selection);
      return;
    }
    enterSource(selection);
  }, [selection, closable, currentSource, enterSource, close]);

  const confirmSwap = useCallback(() => {
    const target = swapTarget;
    setSwapTarget(null);
    if (target === null) return;
    setImportDone(false);
    void clearAccount()
      .then((status) => {
        $accountStatus.set(status);
        enterSource(target);
      })
      .catch((cause: unknown) => {
        setStep(errorStep(target, cause));
      });
  }, [swapTarget, enterSource]);

  const cancelSwap = useCallback(() => {
    setSwapTarget(null);
  }, []);

  // Registering the Apple Mail source first is what lets the grant
  // poll continue on its own once System Settings reports the toggle.
  const registerSourceAndOpenSettings = useCallback(() => {
    void chooseAppleMail()
      .then((status) => {
        $accountStatus.set(status);
      })
      .catch((cause: unknown) => {
        setStep(errorStep("apple", cause));
      });
    openFullDiskAccessSettings();
  }, []);

  const relaunchInstead = useCallback(() => {
    void relaunchApp().catch((e: unknown) => {
      console.error("[anymatter] relaunch failed:", e);
    });
  }, []);

  // The FDA step re-tests every tick and continues on its own the
  // moment macOS reports the grant; no relaunch needed.
  useEffect(() => {
    if (step.name !== "apple-access") return;
    const timer = setInterval(() => {
      void checkAccess()
        .then(({ access }) => {
          if (access === "granted") startApple();
        })
        .catch((e: unknown) => {
          console.error("[anymatter] account_check_access failed:", e);
        });
    }, ACCESS_POLL_INTERVAL_MS);
    return () => {
      clearInterval(timer);
    };
  }, [step.name, startApple]);

  const appleProgress = step.name === "progress" && step.source === "apple";

  // The subscription lives with the flow, not with the progress step:
  // the backend emits the pre-count progress(0, total) immediately after
  // the import invoke, and a subscription created in the progress
  // step's own effect loses that first event ("0 of 0" stays on
  // screen). Non-importing payloads are ignored — only the importing
  // shape carries counters.
  const handleAccountProgress = useCallback(
    (progress: AccountProgressEvent) => {
      if (progress.phase !== "importing") return;
      const { done, total } = progress;
      if (done === undefined || total === undefined) return;
      setStep((current) =>
        current.name === "progress" && current.source === "mbox"
          ? { ...current, done, total }
          : current,
      );
    },
    [],
  );

  useEffect(() => {
    const subscription = onAccountProgress(handleAccountProgress);
    return () => {
      void subscription
        .then((unlisten) => {
          unlisten();
        })
        .catch((e: unknown) => {
          console.error("[anymatter] progress unlisten failed:", e);
        });
    };
  }, [handleAccountProgress]);

  // The connected screen is derived, not a step: closeConditionMet turns
  // true from store updates that arrive while the step is still
  // "progress", and holding the dialog open is a one-line switch away —
  // see ACCOUNT_CLOSE_CONDITION. The ingest inputs only feed it on the
  // Apple Mail path: an empty mailbox (reading with a zero count) is
  // read, and a failed first pass swaps the step for the error view.
  const failureStep =
    step.name === "progress" && step.source === "apple"
      ? appleProgressFailureView(jobs, ingest)
      : null;
  const view = failureStep ?? step;
  const closeReady =
    step.name === "progress" &&
    failureStep === null &&
    closeConditionMet(ACCOUNT_CLOSE_CONDITION, {
      importDone,
      mirrorSync: findJob(jobs, "mirror_sync"),
      embedding: findJob(jobs, "embedding_backfill"),
      ingestPhase: appleProgress ? ingest?.phase ?? null : null,
      ingestMessageCount: appleProgress ? ingest?.messageCount ?? null : null,
    });

  useEffect(() => {
    if (!closeReady) return;
    const timer = setTimeout(() => {
      closeAccountDialog();
      setStep({ name: "closed" });
    }, CONNECTED_SCREEN_MS);
    return () => {
      clearTimeout(timer);
    };
  }, [closeReady]);

  const retryFromError = useCallback(() => {
    if (view.name !== "error") return;
    enterSource(view.source);
  }, [view, enterSource]);

  // The escape hatch from any walled-in state: source_exists (and a
  // rollback that failed mid-import) leave an active source behind, so
  // only a wipe returns the dialog to a usable choose step.
  const startOver = useCallback(() => {
    const source = view.name === "error" ? view.source : null;
    if (source === null) return;
    void clearAccount()
      .then((status) => {
        $accountStatus.set(status);
        setStep({ name: "choose" });
      })
      .catch((cause: unknown) => {
        setStep(errorStep(source, cause));
      });
  }, [view]);

  const backToChoose = useCallback(() => {
    setStep({ name: "choose" });
  }, []);

  let progressLineText: string | null = null;
  if (view.name === "progress" && !closeReady) {
    const ingestMessageCount =
      view.source === "apple" ? appleIngestMessageCount(ingest) : null;
    progressLineText = progressLine(
      view.source,
      view.done,
      view.total,
      ingestMessageCount,
    );
  }

  const progressPercent =
    view.name === "progress" && view.total > 0
      ? percent(view.done, view.total)
      : undefined;

  return {
    step,
    view,
    selection,
    swapTarget,
    currentSource,
    closable,
    closeReady,
    progressLineText,
    progressPercent,
    choose: setSelection,
    continueFromChoose,
    confirmSwap,
    cancelSwap,
    registerSourceAndOpenSettings,
    importFile,
    relaunchInstead,
    retryFromError,
    startOver,
    backToChoose,
    close,
  };
}
