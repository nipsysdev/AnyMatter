import { useCallback, useEffect, useState } from "react";
import { useStore } from "@nanostores/react";
import { basename } from "@tauri-apps/api/path";
import {
  Alert,
  AlertDescription,
  AlertTitle,
} from "@/components/ui/alert";
import {
  AlertDialog,
  AlertDialogAction,
  AlertDialogCancel,
  AlertDialogContent,
  AlertDialogDescription,
  AlertDialogFooter,
  AlertDialogHeader,
  AlertDialogTitle,
} from "@/components/ui/alert-dialog";
import { Button } from "@/components/ui/button";
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogHeader,
  DialogTitle,
} from "@/components/ui/dialog";
import { Progress } from "@/components/ui/progress";
import { RadioGroup, RadioGroupItem } from "@/components/ui/radio-group";
import JobsRow from "../jobs/JobsRow";
import { $jobs, type JobsStatus } from "../jobs/store";
import { openFullDiskAccessSettings } from "../ingest/store";
import { $ingestStatus, type IngestStatus } from "../ingest/store";
import IngestRow from "../ingest/IngestRow";
import NoticeRow from "../store/NoticeRow";
import { toError } from "../ipc";
import { formatCount } from "@/lib/format";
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
  type SourceKind,
} from "./ipc";
import {
  ACCOUNT_CLOSE_CONDITION,
  closeConditionMet,
  progressFailure,
  type ProgressFailureCause,
} from "./closeCondition";
import MboxDropZone from "./MboxDropZone";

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
};

type Step =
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
  | { name: "error"; source: SourceKind; title: string; detail: string | null };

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
    mirrorSync: jobs?.jobs.find((job) => job.id === "mirror_sync") ?? null,
    embedding: null,
    ingestPhase: ingest?.phase ?? null,
    ingestMessageCount: ingest?.messageCount ?? null,
  });
  if (failure === null) return null;
  return {
    name: "error",
    source: "apple",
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

function sourceName(source: SourceKind | null): string {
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
      title: GENERIC_ERROR_TITLE,
      detail: toError(cause),
    };
  }
  return { name: "error", source, title: ERROR_COPY[code], detail: null };
}

export default function AddAccountDialog({
  mode,
}: {
  readonly mode: AccountDialogMode;
}) {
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

  const openAppleSettings = useCallback(() => {
    void chooseAppleMail()
      .then((status) => {
        $accountStatus.set(status);
      })
      .catch((cause: unknown) => {
        setStep(errorStep("apple", cause));
      });
    openFullDiskAccessSettings();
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

  const progressSource = step.name === "progress" ? step.source : null;
  const appleProgress = step.name === "progress" && step.source === "apple";

  // The backend emits import progress during the write transaction;
  // only the counter display follows it — flow control rides the
  // importMbox promise.
  useEffect(() => {
    if (progressSource !== "mbox") return;
    const subscription = onAccountProgress((progress) => {
      setStep((current) =>
        current.name === "progress"
          ? { ...current, done: progress.done, total: progress.total }
          : current,
      );
    });
    return () => {
      void subscription
        .then((unlisten) => {
          unlisten();
        })
        .catch((e: unknown) => {
          console.error("[anymatter] progress unlisten failed:", e);
        });
    };
  }, [progressSource]);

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
      mirrorSync: jobs?.jobs.find((job) => job.id === "mirror_sync") ?? null,
      embedding: jobs?.jobs.find((job) => job.id === "embedding_backfill") ?? null,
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

  const backToChoose = useCallback(() => {
    setStep({ name: "choose" });
  }, []);

  const progressPercent =
    view.name === "progress" && view.total > 0
      ? Math.min(100, Math.max(0, Math.round((view.done / view.total) * 100)))
      : undefined;

  return (
    <>
      <Dialog
        open={step.name !== "closed"}
        onOpenChange={(open) => {
          if (!open) close();
        }}
      >
        <DialogContent
          aria-describedby={undefined}
          showCloseButton={closable}
          onEscapeKeyDown={(event) => {
            if (!closable) event.preventDefault();
          }}
          onPointerDownOutside={(event) => {
            if (!closable) event.preventDefault();
          }}
          onInteractOutside={(event) => {
            if (!closable) event.preventDefault();
          }}
          className="max-w-md"
        >
          {step.name === "choose" && (
            <>
              <DialogHeader>
                <DialogTitle>Connect a mail source</DialogTitle>
                <DialogDescription>
                  {closable
                    ? "AnyMatter reads one source at a time. Switching replaces the current one."
                    : "AnyMatter reads your mail locally so you can search it and ask questions about it. Choose where your mail comes from."}
                </DialogDescription>
              </DialogHeader>
              <RadioGroup
                value={selection ?? ""}
                onValueChange={(value) => {
                  setSelection(value as SourceKind);
                }}
                className="gap-2"
              >
                <label className="flex cursor-pointer items-start gap-3 rounded-lg border border-border p-3 transition-colors hover:bg-accent">
                  <RadioGroupItem value="apple" className="mt-0.5" />
                  <span className="grid gap-0.5">
                    <span className="text-sm font-medium">Apple Mail</span>
                    <span className="text-xs text-muted-foreground">
                      Read your Apple Mail in place. Needs Full Disk Access —
                      a broad Mac permission granted in System Settings.
                    </span>
                  </span>
                </label>
                <label className="flex cursor-pointer items-start gap-3 rounded-lg border border-border p-3 transition-colors hover:bg-accent">
                  <RadioGroupItem value="mbox" className="mt-0.5" />
                  <span className="grid gap-0.5">
                    <span className="text-sm font-medium">A .mbox file</span>
                    <span className="text-xs text-muted-foreground">
                      Import a mail archive file. No extra permission needed.
                    </span>
                  </span>
                </label>
              </RadioGroup>
              <Button type="button" disabled={selection === null} onClick={continueFromChoose}>
                Continue
              </Button>
              {closable && currentSource !== null && (
                <div className="flex flex-col gap-1.5 border-t pt-3">
                  <span className="text-xs font-medium text-muted-foreground">
                    Connection
                  </span>
                  <IngestRow />
                  <NoticeRow />
                  <JobsRow />
                </div>
              )}
            </>
          )}
          {step.name === "apple-access" && (
            <>
              <DialogHeader>
                <DialogTitle>
                  AnyMatter would like to read your Mail
                </DialogTitle>
                <DialogDescription>
                  Continue in System Settings — this dialog waits here.
                </DialogDescription>
              </DialogHeader>
              <Alert>
                <AlertTitle>
                  AnyMatter would like to read your Mail so that you can
                  search it and ask questions about it.
                </AlertTitle>
                <AlertDescription>
                  Full Disk Access is a broad Mac permission that macOS grants
                  app by app, and it covers far more than Mail. AnyMatter only
                  reads your Mail data and never writes anything. You can
                  change this later in System Settings.
                </AlertDescription>
              </Alert>
              <div className="grid gap-2">
                <Button type="button" onClick={openAppleSettings}>
                  Open System Settings
                </Button>
                <p className="text-xs text-muted-foreground">
                  Waiting for Full Disk Access — this dialog continues on its
                  own once it's granted.
                </p>
              </div>
              <div className="flex justify-end">
                <Button
                  type="button"
                  variant="link"
                  size="sm"
                  className="text-muted-foreground"
                  onClick={() => {
                    void relaunchApp().catch((e: unknown) => {
                      console.error("[anymatter] relaunch failed:", e);
                    });
                  }}
                >
                  Relaunch instead
                </Button>
              </div>
            </>
          )}
          {step.name === "mbox" && (
            <>
              <DialogHeader>
                <DialogTitle>Import a .mbox file</DialogTitle>
                <DialogDescription>
                  Choose a mail archive exported from Apple Mail or another
                  mail app.
                </DialogDescription>
              </DialogHeader>
              <MboxDropZone onFile={importFile} />
              <div className="flex justify-end">
                <Button type="button" variant="outline" onClick={backToChoose}>
                  Back
                </Button>
              </div>
            </>
          )}
          {view.name === "progress" && (
            <>
              {closeReady ? (
                <DialogHeader>
                  <DialogTitle>Connected</DialogTitle>
                  <DialogDescription>
                    AnyMatter keeps building its search index in the background.
                  </DialogDescription>
                </DialogHeader>
              ) : (
                <DialogHeader>
                  <DialogTitle>
                    {view.source === "apple"
                      ? "Reading Apple Mail"
                      : `Importing ${view.fileLabel ?? "your file"}`}
                  </DialogTitle>
                  <DialogDescription>
                    {progressLine(
                      view.source,
                      view.done,
                      view.total,
                      view.source === "apple"
                        ? appleIngestMessageCount(ingest)
                        : null,
                    )}
                  </DialogDescription>
                </DialogHeader>
              )}
              <Progress value={progressPercent} />
            </>
          )}
          {view.name === "error" && (
            <>
              <DialogHeader>
                <DialogTitle>{view.title}</DialogTitle>
                {view.detail !== null && (
                  <DialogDescription role="alert">
                    {view.detail}
                  </DialogDescription>
                )}
              </DialogHeader>
              <div className="flex justify-end gap-2">
                <Button type="button" variant="outline" onClick={backToChoose}>
                  Back
                </Button>
                <Button type="button" onClick={retryFromError}>
                  Try again
                </Button>
              </div>
            </>
          )}
        </DialogContent>
      </Dialog>
      <AlertDialog
        open={swapTarget !== null}
        onOpenChange={(open) => {
          if (!open) setSwapTarget(null);
        }}
      >
        <AlertDialogContent>
          <AlertDialogHeader>
            <AlertDialogTitle>
              Replace {currentSource?.label ?? "your current source"} with{" "}
              {sourceName(swapTarget)}?
            </AlertDialogTitle>
            <AlertDialogDescription>
              Switching replaces your current source. Everything AnyMatter
              holds goes — the mail, the index, and every note, fact, and
              filing made on it. This cannot be undone.
            </AlertDialogDescription>
          </AlertDialogHeader>
          <AlertDialogFooter>
            <AlertDialogCancel>Cancel</AlertDialogCancel>
            <AlertDialogAction onClick={confirmSwap}>
              Replace and wipe
            </AlertDialogAction>
          </AlertDialogFooter>
        </AlertDialogContent>
      </AlertDialog>
    </>
  );
}
