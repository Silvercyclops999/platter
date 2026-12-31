import { useState } from "react";
import { Button } from "../components/Button";
import { backend } from "../lib/backend";
import { setupProblemWords, useSetupProblem } from "../lib/setupProblem";
import { Logo } from "../shell/Logo";
import { WindowBar } from "../shell/TopBar";
import { useApp } from "../stores/app";

/**
 * Signed in to Plex, with nothing to connect to: the account has no server,
 * or plex.tv didn't answer. Says which, what to do, and keeps looking.
 */
export function SetupProblemPage() {
  const auth = useApp((s) => s.auth);
  const { looking, lookAgain } = useSetupProblem();
  const [leaving, setLeaving] = useState(false);
  if (!auth?.problem) return null;
  const w = setupProblemWords(auth.problem, auth.username ?? null, "computer");
  return (
    <div className="welcome">
      <WindowBar />
      <div className="welcome__panel" role="main" data-testid="setup-problem" data-problem={auth.problem}>
        <Logo size={48} />
        <h1 className="welcome__title">{w.title}</h1>
        <p className="welcome__lead">{w.lead}</p>
        {w.steps.length > 0 && (
          <ol className="welcome__steps">
            {w.steps.map((s) => (
              <li key={s}>{s}</li>
            ))}
          </ol>
        )}
        <p className="welcome__waiting" role="status">
          <span className="welcome__pulse" aria-hidden="true" />
          {looking ? "Looking now…" : w.waiting}
        </p>
        <div className="welcome__actions">
          <Button variant="primary" onClick={lookAgain} disabled={looking}>
            {w.retry}
          </Button>
          <Button
            variant="ghost"
            disabled={leaving}
            onClick={() => {
              setLeaving(true);
              void backend.authSignOut().finally(() => setLeaving(false));
            }}
          >
            Use another Plex account
          </Button>
        </div>
      </div>
    </div>
  );
}
