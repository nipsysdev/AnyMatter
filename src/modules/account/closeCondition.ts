export type CloseConditionInput = {
  importDone: boolean;
};

// The dialog closes into the app when this predicate first turns true:
// the import finished — indexing keeps running in the background with
// its progress on the header handle.
export function closeConditionMet(input: CloseConditionInput): boolean {
  return input.importDone;
}
