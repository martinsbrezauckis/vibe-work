/**
 * Voice-chat speech requests and state updates. Depends on the core and voice-chat store;
 * called by createVoiceChat. Latency stamps keep the first time each stage is reached.
 */
import type { SpeechRequest, SpeechResult } from "../protocol/core";
import type { VoiceLatency } from "../features/voice/voiceLatency";
import type { CoreController } from "./coreStore";
import type { Store } from "./createStore";
import type { VoiceChatState } from "./voiceChatState";

/** Binds the controller's request, patch and latency helpers to its existing store. */
export function createVoiceChatHelpers(
  core: CoreController,
  store: Store<VoiceChatState>,
  now: () => number,
) {
  const entryOf = (id: string | null) => (id === null ? undefined : core.store.get().sessions[id]);
  const owner = () => (store.get().on ? store.get().owner : null);
  const speech = async (request: SpeechRequest): Promise<SpeechResult> => {
    const r = await core.run({ type: "speech", request });
    if (r.type !== "speech") throw new Error("unexpected answer to a speech request");
    return r.result;
  };
  const patch = (p: Partial<VoiceChatState>) => {
    store.set((s) => ({ ...s, ...p }));
  };
  const stamp = (stage: keyof VoiceLatency): void => {
    const t = store.get().latency;
    if (t !== null && t[stage] === null) patch({ latency: { ...t, [stage]: now() } });
  };
  return { speech, patch, stamp, entryOf, owner };
}
