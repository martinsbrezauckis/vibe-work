/** Plain access-change notices from Vibe history, including older entries without structured names.
 * Depends on history accessors and canonical current/retired access labels; called by NoticeRow and DividerRow.
 */
import { TEXT, term } from "../../../vocabulary";
import { type Obj, detailOf, obj, str } from "./entries";

/** Display the recorded mode; a retired history label is not the chat's migrated current mode. */
export function noticeText(entry: Obj): string {
  const message = str(entry["message"]) ?? "";
  const detail = detailOf(entry);
  if (detail["kind"] !== "agent_changed" && entry["kind"] !== "agent_change") return message;
  const agent =
    str(detail["agentName"]) ??
    str(obj(entry["details"])?.["agent"]) ??
    /^Agent changed to (.+)$/.exec(message)?.[1] ??
    null;
  const id = agent === "vw-plan" ? "plan" : agent;
  if (id === null || id.trim() === "") return `${TEXT.accessMode} changed.`;
  return `${TEXT.accessMode} changed to ${term("accessModes", id).name}.`;
}
