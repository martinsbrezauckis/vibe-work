/**
 * Gives the diagrams drawn inside it a way to open the larger view of one chat (components never import features:
 * MermaidBlock reads `DiagramViewContext`). The transcript provides it for its chat; the File tab provides it for a
 * Markdown preview while a chat is selected. Anywhere else (the Skills page, the New chat screen) there is none and
 * a diagram has no Open larger button.
 * Depends on: AppContext, open, components/markdown/diagramView. Called by: Transcript, FileTab.
 */
import { type ReactElement, type ReactNode, useMemo } from "react";
import { DiagramViewContext } from "../../components/markdown/diagramView";
import { useApp } from "../shell/AppContext";
import { useShellState } from "../shell/hooks";
import { openDiagram } from "./open";

/** The larger view of the chat `sessionId`. */
export function DiagramOpenerProvider({
  sessionId,
  children,
}: {
  sessionId: string | null;
  children: ReactNode;
}): ReactElement {
  const app = useApp();
  const open = useMemo(
    () =>
      sessionId === null || app.core === null
        ? null
        : (source: string) => {
            openDiagram(app, sessionId, source);
          },
    [app, sessionId],
  );
  return <DiagramViewContext.Provider value={open}>{children}</DiagramViewContext.Provider>;
}

/** The same for whatever chat is selected (a Markdown file preview); none on the New chat screen. */
export function SelectedChatDiagramOpener({ children }: { children: ReactNode }): ReactElement {
  const selected = useShellState((s) => s.selected);
  return <DiagramOpenerProvider sessionId={selected}>{children}</DiagramOpenerProvider>;
}
