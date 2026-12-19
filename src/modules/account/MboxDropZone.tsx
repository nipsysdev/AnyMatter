import { useCallback, useEffect, useRef, useState } from "react";
import { open } from "@tauri-apps/plugin-dialog";
import { getCurrentWebview } from "@tauri-apps/api/webview";
import type { PhysicalPosition } from "@tauri-apps/api/dpi";

const MBOX_EXTENSION = /\.mbox$/i;

// An Apple Mail "Export Mailbox" lands on disk as a .mbox package (a
// directory holding an inner "mbox" file); the backend resolves it to
// the inner file, so any path ending in .mbox is accepted here.

export const NOT_MBOX_MESSAGE =
  "That's not a .mbox file. Choose a file whose name ends in .mbox.";

export const MULTIPLE_FILES_MESSAGE = "Choose one file at a time.";

// The webview's native drag-drop is enabled (Tauri default), so file
// drops arrive as onDragDropEvent paths — HTML5 drop events never fire
// for files while it is on.
export default function MboxDropZone({
  onFile,
}: {
  readonly onFile: (path: string) => void;
}) {
  const [dragOver, setDragOver] = useState(false);
  const [rejection, setRejection] = useState<string | null>(null);
  const zoneRef = useRef<HTMLDivElement | null>(null);
  const acceptInFlight = useRef(false);

  // The reset keeps the guard tied to one accept: if the zone is ever
  // kept mounted across an error recovery, a stuck guard would
  // silently ignore every later drop.
  useEffect(() => {
    return () => {
      acceptInFlight.current = false;
    };
  }, []);

  // The drag-drop event is webview-scoped: its position is physical
  // pixels relative to the webview's top-left corner (Tauri
  // DragDropEvent), while getBoundingClientRect is CSS pixels from the
  // same corner, so the payload is divided by the device scale factor
  // before the hit-test. Without it the zone highlights and accepts
  // drops anywhere in the window.
  function isInsideZone(position: PhysicalPosition): boolean {
    const element = zoneRef.current;
    if (element === null) return false;
    const scaleFactor = window.devicePixelRatio || 1;
    const x = position.x / scaleFactor;
    const y = position.y / scaleFactor;
    const rect = element.getBoundingClientRect();
    return (
      x >= rect.left && x <= rect.right && y >= rect.top && y <= rect.bottom
    );
  }

  const accept = useCallback(
    (paths: string[]) => {
      if (acceptInFlight.current) return;
      if (paths.length > 1) {
        setRejection(MULTIPLE_FILES_MESSAGE);
        return;
      }
      const path = paths[0];
      if (path === undefined) return;
      if (!MBOX_EXTENSION.test(path)) {
        setRejection(NOT_MBOX_MESSAGE);
        return;
      }
      acceptInFlight.current = true;
      setRejection(null);
      onFile(path);
    },
    [onFile],
  );

  useEffect(() => {
    const subscription = getCurrentWebview().onDragDropEvent((event) => {
      if (event.payload.type === "enter") {
        setRejection(null);
        setDragOver(isInsideZone(event.payload.position));
      } else if (event.payload.type === "over") {
        setDragOver(isInsideZone(event.payload.position));
      } else if (event.payload.type === "leave") {
        setDragOver(false);
      } else {
        if (!isInsideZone(event.payload.position)) return;
        setDragOver(false);
        accept(event.payload.paths);
      }
    });
    return () => {
      void subscription
        .then((unlisten) => {
          unlisten();
        })
        .catch((cause: unknown) => {
          console.error("[anymatter] drag-drop unlisten failed:", cause);
        });
    };
  }, [accept]);

  function pickFile() {
    setRejection(null);
    void open({
      multiple: false,
      directory: false,
      filters: [{ name: "Mail archive", extensions: ["mbox"] }],
    })
      .then((path) => {
        if (path !== null) onFile(path);
      })
      .catch((cause: unknown) => {
        console.error("[anymatter] mbox file picker failed:", cause);
      });
  }

  return (
    <div>
      <div
        ref={zoneRef}
        role="button"
        tabIndex={0}
        aria-label="Drop your .mbox file or exported mailbox here"
        data-drag-over={dragOver || undefined}
        className="flex cursor-pointer flex-col items-center gap-1 rounded-xl border-2 border-dashed border-border px-6 py-10 text-center transition-colors hover:bg-accent aria-disabled:cursor-default data-drag-over:bg-accent"
        onClick={pickFile}
        onKeyDown={(event) => {
          if (event.key === "Enter" || event.key === " ") pickFile();
        }}
      >
        <span className="text-sm font-medium">
          Drop your .mbox file or exported mailbox here
        </span>
        <span className="text-xs text-muted-foreground">
          or click to browse your files
        </span>
      </div>
      {rejection !== null && (
        <p role="alert" className="mt-2 text-xs text-destructive">
          {rejection}
        </p>
      )}
    </div>
  );
}
