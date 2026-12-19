import { useCallback, useEffect, useRef, useState } from "react";
import { useStore } from "@nanostores/react";
import { basename } from "@tauri-apps/api/path";
import { $jobs, findJob, resetJobs } from "../jobs/store";
import type { JobsStatus } from "../jobs/store";
import { openFullDiskAccessSettings } from "../ingest/store";
import { $ingestStatus, resetIngestStatus } from "../ingest/store";
import type { IngestStatus } from "../ingest/store";
import { toError } from "../ipc";
import { percent } from "@/lib/format";
import {
  ARCHIVE_UNREADABLE_DETAIL,
  ERROR_COPY,
  GENERIC_ERROR_TITLE,
  MAIL_ABSENT_TITLE,
  progressFailureTitle,
  progressLine,
} from "./copy";
import {
  $accountStatus,
  $accountStatusFailed,
  closeAccountDialog,
  retryAccountStatus,
  type AccountDialogMode,
} from "./store";
import {
  accountErrorCode,
  checkAccess,
  chooseAppleMail,
  clearAccount,
  fetchAccountStatus,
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
} from "./closeCondition";

export const ACCESS_POLL_INTERVAL_MS = 1500;

export const CONNECTED_SCREEN_MS = 1200;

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
      source: SourceKind | null;
      code: AccountErrorCode | null;
      title: string;
      detail: string | null;
    };

// The step the first-run dialog opens on when the status pull is
// exhausted: there is no source to name, so the generic title with the
// archive detail stands in for a code-specific copy.
function unreadableArchiveStep(): Step {
  return {
    name: "error",
    source: null,
    code: null,
    title: GENERIC_ERROR_TITLE,
    detail: ARCHIVE_UNREADABLE_DETAIL,
  };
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
  const [step, setStep] = useState<Step>(() =>
    $accountStatusFailed.get() ? unreadableArchiveStep() : { name: "choose" },
  );
  const [selection, setSelection] = useState<SourceKind | null>(null);
  const [swapTarget, setSwapTarget] = useState<SourceKind | null>(null);
  const [importDone, setImportDone] = useState(false);
  const importInFlight = useRef(false);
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
    if (importInFlight.current) return;
    importInFlight.current = true;
    void basename(path)
      .then((fileLabel) => {
        setStep({ name: "progress", source: "mbox", fileLabel, done: 0, total: 0 });
        return importMbox(path);
      })
      .then((status) => {
        importInFlight.current = false;
        $accountStatus.set(status);
        setImportDone(true);
      })
      .catch((cause: unknown) => {
        importInFlight.current = false;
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
        // Client-side reset: the new source's progress step must not
        // read the previous account's counters even if the backend's
        // reset events were missed.
        resetJobs();
        resetIngestStatus();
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
    void relaunchApp().catch((cause: unknown) => {
      console.error("[anymatter] relaunch failed:", cause);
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
        .catch((cause: unknown) => {
          console.error("[anymatter] account_check_access failed:", cause);
        });
    }, ACCESS_POLL_INTERVAL_MS);
    return () => {
      clearInterval(timer);
    };
  }, [step.name, startApple]);

  const inAppleProgress = step.name === "progress" && step.source === "apple";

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
        .catch((cause: unknown) => {
          console.error("[anymatter] progress unlisten failed:", cause);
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
      ingestPhase: inAppleProgress ? ingest?.phase ?? null : null,
      ingestMessageCount: inAppleProgress ? ingest?.messageCount ?? null : null,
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
    if (view.source === null) {
      void retryAccountStatus()
        .then((status) => {
          if (status.source !== null) {
            closeAccountDialog();
            setStep({ name: "closed" });
            return;
          }
          setStep({ name: "choose" });
        })
        .catch(() => {
          setStep(unreadableArchiveStep());
        });
      return;
    }
    enterSource(view.source);
  }, [view, enterSource]);

  // The escape hatch from any walled-in state: source_exists (and a
  // rollback that failed mid-import) leave an active source behind, so
  // only a wipe returns the dialog to a usable choose step. The status
  // is refreshed first: a source that is already gone goes straight
  // back to choose without a second wipe.
  const startOver = useCallback(() => {
    const source = view.name === "error" ? view.source : null;
    if (source === null) return;
    void fetchAccountStatus()
      .then((status) => {
        $accountStatus.set(status);
        if (status.source === null) {
          setStep({ name: "choose" });
          return;
        }
        return clearAccount().then((cleared) => {
          $accountStatus.set(cleared);
          setStep({ name: "choose" });
        });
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
