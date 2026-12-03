/**
 * Plain note for the realtime speech proxy failure selected by the speech route.
 * Depends on: the speech error sentence. Called by: DictationStrip and VoiceChatStrip.
 * The recording and chat states stay in their stores; this only explains the selected failure.
 */
const PROXY_FAILURE = "Vibe Work could not reach the proxy.";
const NETWORK_FAILURE =
  /^Could not reach Mistral: (?:the connection failed|the request timed out|the connection timed out|the secure connection failed|the request failed)\.$/u;

/** Explain the proxy failure in the current voice mode without claiming an empty transcript was saved. */
export function proxyNote(
  note: string | null,
  mode: "dictation" | "voiceChat",
  recording: boolean,
): string | null {
  if (note !== PROXY_FAILURE) {
    if (note === null || !NETWORK_FAILURE.test(note)) return note;
    const retained = mode === "dictation" ? "Your draft is unchanged." : "Your chat is unchanged.";
    return `Vibe Work could not reach Mistral to make the text. ${retained} Check your network, or your proxy address and port in Settings > Network, then try the microphone again.`;
  }
  const retained = recording
    ? mode === "dictation"
      ? "Your draft stays in the text box, and the microphone keeps recording."
      : "Your chat stays open, and the microphone keeps recording."
    : mode === "dictation"
      ? "Any transcribed words stay in your draft or this chat if sent."
      : "Your chat stays open.";
  return `Live text stopped because Vibe Work could not reach your proxy. ${retained} Check your proxy address and port in Settings > Network or your company network or VPN, then try the microphone again.`;
}
