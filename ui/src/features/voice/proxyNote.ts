/**
 * Plain note for the realtime speech proxy failure selected by the speech route.
 * Depends on: the speech error sentence. Called by: DictationStrip and VoiceChatStrip.
 * The recording and chat states stay in their stores; this only explains the selected failure.
 */
const PROXY_FAILURE = "Vibe Work could not reach the proxy.";

/** Explain the proxy failure in the current voice mode without claiming an empty transcript was saved. */
export function proxyNote(
  note: string | null,
  mode: "dictation" | "voiceChat",
  recording: boolean,
): string | null {
  if (note !== PROXY_FAILURE) return note;
  const retained = recording
    ? mode === "dictation"
      ? "Your draft stays in the text box, and the microphone keeps recording."
      : "Your chat stays open, and the microphone keeps recording."
    : mode === "dictation"
      ? "Any transcribed words stay in your draft or this chat if sent."
      : "Your chat stays open.";
  return `Live text stopped because Vibe Work could not reach your proxy. ${retained} Check your proxy address and port in Settings > Network or your company network or VPN, then try the microphone again.`;
}
