import { useCallback, useEffect, useRef, useState } from "react";
import { useStore } from "@nanostores/react";
import { basename } from "@tauri-apps/api/path";
import { $jobs, findJob } from "../jobs/store";
import { percent } from "@/lib/format";
import {
  ARCHIVE_UNREADABLE_DETAIL,
  ERROR_COPY,
  GENERIC_ERROR_TITLE,
  UNKNOWN_ERROR_DETAIL,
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
  clearAccount,
  fetchAccountStatus,
  importMbox,
  onAccountProgress,
  type AccountErrorCode,
  type AccountProgressEvent,
  type AccountSource,
} from "./ipc";
import { ACCOUNT_CLOSE_CONDITION, closeConditionMet } from "./closeCondition";

export const CONNECTED_SCREEN_MS = 1200;

export type Step =
  | { name: "mbox" }
  | {
      name: "progress";
      fileLabel: string | null;
      done: number;
      total: number;
    }
  | { name: "closed" }
  | {
      name: "error";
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
    code: null,
    title: GENERIC_ERROR_TITLE,
    detail: ARCHIVE_UNREADABLE_DETAIL,
  };
}

function errorStep(cause: unknown): Step {
  const code = accountErrorCode(cause);
  if (code === null) {
    // An unknown code is backend prose the dialog never promised to
    // show: name the generic failure, not the raw message.
    return {
      name: "error",
      code: null,
      title: GENERIC_ERROR_TITLE,
      detail: UNKNOWN_ERROR_DETAIL,
    };
  }
  return {
    name: "error",
    code,
    title: ERROR_COPY[code],
    detail: null,
  };
}

export type AddAccountFlow = {
  step: Step;
  view: Step;
  startOverPending: boolean;
  swapTarget: string | null;
  currentSource: AccountSource | null;
  closable: boolean;
  closeReady: boolean;
  progressLineText: string | null;
  progressPercent: number | undefined;
  importFile: (path: string) => void;
  confirmSwap: () => void;
  cancelSwap: () => void;
  retryFromError: () => void;
  startOver: () => void;
  confirmStartOver: () => void;
  cancelStartOver: () => void;
  backToImport: () => void;
  close: () => void;
};

export function useAddAccountFlow(
  mode: AccountDialogMode,
): AddAccountFlow {
  const [step, setStep] = useState<Step>(() =>
    $accountStatusFailed.get() ? unreadableArchiveStep() : { name: "mbox" },
  );
  // The file a swap would import, held while the wipe confirmation is
  // on screen; the import starts only after the user confirms.
  const [swapTarget, setSwapTarget] = useState<string | null>(null);
  // The wipe behind the first-run Start over is held open until the
  // user confirms it, exactly like the switcher's swap wipe.
  const [startOverPending, setStartOverPending] = useState(false);
  const [importDone, setImportDone] = useState(false);
  const importInFlight = useRef(false);
  const account = useStore($accountStatus);
  const jobs = useStore($jobs);
  const currentSource = account?.source ?? null;
  const closable = mode === "switcher";

  const runImport = useCallback((path: string) => {
    if (importInFlight.current) return;
    importInFlight.current = true;
    void basename(path)
      .then((fileLabel) => {
        setStep({ name: "progress", fileLabel, done: 0, total: 0 });
        return importMbox(path);
      })
      .then((status) => {
        importInFlight.current = false;
        $accountStatus.set(status);
        setImportDone(true);
      })
      .catch((cause: unknown) => {
        importInFlight.current = false;
        setStep(errorStep(cause));
      });
  }, []);

  // A source that already exists makes the drop a replacement: hold it
  // behind the swap confirmation, then wipe and import.
  const importFile = useCallback(
    (path: string) => {
      if (currentSource !== null) {
        setSwapTarget(path);
        return;
      }
      runImport(path);
    },
    [currentSource, runImport],
  );

  // Closing works both ways: the host app drops the dialog on the atom,
  // and a standalone render unmounts the content through the "closed"
  // step.
  const close = useCallback(() => {
    if (!closable) return;
    closeAccountDialog();
    setStep({ name: "closed" });
  }, [closable]);

  const confirmSwap = useCallback(() => {
    const target = swapTarget;
    setSwapTarget(null);
    if (target === null) return;
    setImportDone(false);
    void clearAccount()
      .then((status) => {
        $accountStatus.set(status);
        runImport(target);
      })
      .catch((cause: unknown) => {
        setStep(errorStep(cause));
      });
  }, [swapTarget, runImport]);

  const cancelSwap = useCallback(() => {
    setSwapTarget(null);
  }, []);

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
        current.name === "progress"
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
  // true from the store updates that arrive while the step is still
  // "progress", and holding the dialog open is a one-line switch away —
  // see ACCOUNT_CLOSE_CONDITION.
  const closeReady =
    step.name === "progress" &&
    closeConditionMet(ACCOUNT_CLOSE_CONDITION, {
      importDone,
      embedding: findJob(jobs, "embedding_backfill"),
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

  const view = step;

  const retryFromError = useCallback(() => {
    if (view.name !== "error") return;
    void retryAccountStatus()
      .then((status) => {
        if (status.source !== null) {
          closeAccountDialog();
          setStep({ name: "closed" });
          return;
        }
        setStep({ name: "mbox" });
      })
      .catch(() => {
        setStep(unreadableArchiveStep());
      });
  }, [view]);

  // The escape hatch from any walled-in state: source_exists (and a
  // rollback that failed mid-import) leave an active source behind, so
  // only a wipe returns the dialog to a usable import step. The status
  // is refreshed first: a source that is already gone goes straight
  // back without a second wipe. A source that remains arms the same
  // wipe confirmation the switcher shows before clearing — the clear
  // takes everything, so it never runs on a single click.
  const startOver = useCallback(() => {
    if (view.name !== "error") return;
    void fetchAccountStatus()
      .then((status) => {
        $accountStatus.set(status);
        if (status.source === null) {
          setStep({ name: "mbox" });
          return;
        }
        setStartOverPending(true);
      })
      .catch((cause: unknown) => {
        setStep(errorStep(cause));
      });
  }, [view]);

  const cancelStartOver = useCallback(() => {
    setStartOverPending(false);
  }, []);

  const confirmStartOver = useCallback(() => {
    setStartOverPending(false);
    void clearAccount()
      .then((cleared) => {
        $accountStatus.set(cleared);
        setStep({ name: "mbox" });
      })
      .catch((cause: unknown) => {
        setStep(errorStep(cause));
      });
  }, []);

  const backToImport = useCallback(() => {
    setStep({ name: "mbox" });
  }, []);

  let progressLineText: string | null = null;
  if (view.name === "progress" && !closeReady) {
    progressLineText = progressLine(view.done, view.total);
  }

  const progressPercent =
    view.name === "progress" && view.total > 0
      ? percent(view.done, view.total)
      : undefined;

  return {
    step,
    view,
    startOverPending,
    swapTarget,
    currentSource,
    closable,
    closeReady,
    progressLineText,
    progressPercent,
    importFile,
    confirmSwap,
    cancelSwap,
    retryFromError,
    startOver,
    confirmStartOver,
    cancelStartOver,
    backToImport,
    close,
  };
}
