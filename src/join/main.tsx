import { createRoot } from "react-dom/client";
import { JoinPage } from "./JoinPage";
import { parseToken, tokenText } from "./protocol";
import { ntfy } from "./relay";
import { JoinSession } from "./session";
import "../design/tokens.css";
import "./join.css";

/** The relay links use unless the host set its own. */
const DEFAULT_RELAY = "https://ntfy.sh";

const raw = window.location.hash.slice(1);
const token = parseToken(raw);
const session = token ? new JoinSession(token, ntfy(token.relay ?? DEFAULT_RELAY)) : null;
createRoot(document.getElementById("root")!).render(<JoinPage session={session} appLink={token ? `platter://join/${tokenText(token)}` : null} />);
