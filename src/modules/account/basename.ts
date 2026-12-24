// One basename for the whole account module: the flow names the file it
// imports, SwapConfirm names the file it would wipe for, and the test
// helper mirrors the same behavior. Handles both separators so a
// Windows-style path still names its file.
export function fileLabel(path: string | null): string | null {
  if (path === null) return null;
  const lastSeparator = Math.max(
    path.lastIndexOf("/"),
    path.lastIndexOf("\\"),
  );
  return path.slice(lastSeparator + 1);
}
