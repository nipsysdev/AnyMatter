// The dialog closes into the app when this predicate first turns true.
// "messages_read" = the import finished; indexing keeps running in the
// background with its progress on the header handle.
export const ACCOUNT_CLOSE_CONDITION = "messages_read" as const;

export type AccountCloseCondition = typeof ACCOUNT_CLOSE_CONDITION;

export type CloseConditionInput = {
  importDone: boolean;
};

export function closeConditionMet(
  condition: AccountCloseCondition,
  input: CloseConditionInput,
): boolean {
  return condition === ACCOUNT_CLOSE_CONDITION && input.importDone;
}
