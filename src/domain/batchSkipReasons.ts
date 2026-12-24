/** Map the Rust batch processors' skip reasons to localized strings; unknown reasons fall back to the raw text. */
const SKIP_REASON_KEYS: Record<string, string> = {
  "No changes": "noChanges",
  "No config": "noConfig",
  "No cover": "noCover",
  "No enabled metadata source": "noEnabledMetadataSource",
  "No fields need processing": "noFieldsNeedProcessing",
  "No fields to update": "noFieldsToUpdate",
  "No lyrics": "noLyrics",
  "No lyrics operation selected": "noLyricsOperationSelected",
  "No match found": "noMatchFound",
  "No tag edit operation selected": "noTagEditOperationSelected",
  "No usable search query": "noUsableSearchQuery",
  "Same file name": "sameFileName",
  "Converted lyrics are unchanged": "convertedLyricsUnchanged",
  "File was already missing; the library entry was removed": "fileAlreadyMissing"
};

export function skipReasonKey(reason: string): string | undefined {
  return SKIP_REASON_KEYS[reason];
}

/** Localize a batch item's skip/error message; returns the original when there is no mapping. */
export function localizeSkipReason(reason: string, translate: (key: string) => string): string {
  const key = SKIP_REASON_KEYS[reason];
  return key ? translate(`tasks.skipReason.${key}`) : reason;
}
