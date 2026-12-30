/**
 * "Get another copy": shown when Lidarr finished a download, isn't sure about
 * it and wants someone to add it by hand. One tap deletes that download and
 * looks for another; nothing is deleted without it.
 */
import { useState } from "react";
import { anotherCopy } from "../stores/taps";
import { Button } from "./Button";

export function AnotherCopy({ requestId, downloadId, title, onDone }: { requestId: string; downloadId: string; title: string; onDone?: () => void }) {
  const [busy, setBusy] = useState(false);
  const go = async () => {
    setBusy(true);
    const done = await anotherCopy(requestId, downloadId, title);
    setBusy(false);
    if (done) onDone?.();
  };
  return (
    <Button size="sm" variant="secondary" disabled={busy} onClick={() => void go()} title="Deletes this download and looks for another" aria-label={busy ? undefined : `Get another copy of ${title}. Deletes this download`}>
      {busy ? "Getting another copy" : "Get another copy"}
    </Button>
  );
}
