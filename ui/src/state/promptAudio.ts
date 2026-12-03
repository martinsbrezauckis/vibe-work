/** Arrival sounds and optional prompt readings. Uses the shared speech API/player; never replies to a prompt. */
import type { Ask } from "../protocol/core";
import type { CoreState } from "./coreModel";
import type { CoreController } from "./coreStore";
import type { Accessibility } from "./accessibility";
import type { VoiceSettingsStore } from "./voiceSettings";
import type { Player } from "../features/voice/audioPlayer";
import { promptTone } from "../features/voice/promptTone";
import { inProgress, statusOf } from "../features/transcript/model/entries";
import { type Question, questionsOf } from "../features/transcript/model/callbacks";
import { ASK_UPDATE_WAIT_MS, callbackEntry, askWordsFor } from "./askBell";
import { speakable } from "../features/voice/speechText";
import { buttonsFor } from "../features/ask/model";
import { announce } from "./announcer";
import { TEXT, wording } from "../vocabulary";

/** The ask names its own chat, including when another chat is on screen. */
function promptEntry(state: CoreState, ask: Ask) {
  return ask.id.startsWith("callback:")
    ? callbackEntry(state, ask.session ?? "", ask.id.slice(9))
    : null;
}

/** The visible question text and numbered choices, bounded for a short reading. */
function spokenQuestion(questions: readonly Question[], index: number): string {
  const item = questions[index];
  if (item === undefined) return "";
  const question = item.question.replace(/\s+/g, " ").trim().slice(0, 240);
  if (questions.length === 1 && item.options.length === 0)
    return wording(TEXT.promptQuestionFree, { question });
  const head =
    questions.length === 1
      ? wording(TEXT.voiceQuestionAsk, { question })
      : index === 0
        ? wording(TEXT.voiceQuestionMany, {
            count: String(questions.length),
            question,
          })
        : wording(TEXT.voiceQuestionNext, { n: String(index + 1), question });
  const choices = item.options
    .slice(0, 5)
    .map(
      (option, choice) =>
        `${String(choice + 1)}: ${option.label.replace(/\s+/g, " ").trim().slice(0, 90)}.`,
    );
  return [
    head,
    ...(item.multiSelect ? [TEXT.promptQuestionMultiple] : []),
    ...(choices.length === 0 ? [TEXT.promptQuestionType] : choices),
    ...(item.options.length > 5
      ? [
          wording(TEXT.promptQuestionMore, {
            n: String(item.options.length - 5),
          }),
        ]
      : []),
    ...(choices.length > 0 && item.allowOther ? [TEXT.promptQuestionOwn] : []),
  ].join(" ");
}

/** The same question and choice labels as the card; native asks expose only value-free metadata. */
export function promptWords(core: CoreController, ask: Ask): string {
  const state = core.store.get();
  const entry = promptEntry(state, ask);
  if (ask.kind === "user_input") {
    const questions = entry === null ? [] : questionsOf(entry).questions;
    if (questions.length === 0 || questions.every((item) => item.question.trim() === ""))
      return TEXT.promptQuestionMissing;
    const spoken = questions.slice(0, 3).map((_, index) => spokenQuestion(questions, index));
    if (questions.length > 3)
      spoken.push(
        wording(
          questions.length === 4
            ? TEXT.promptQuestionOneMoreQuestion
            : TEXT.promptQuestionMoreQuestions,
          {
            n: String(questions.length - 3),
          },
        ),
      );
    if (!(questions.length === 1 && questions[0]?.options.length === 0))
      spoken.push(TEXT.promptQuestionAnswer);
    return speakable(spoken.join(" "), 1800);
  }
  const words = askWordsFor(state, ask);
  const choices = buttonsFor(ask.offers, null)
    .map((button) => button.label)
    .join(", ");
  return speakable(
    `Vibe asks: ${words.question} ${words.summary}. ${choices}. Answer ${ask.surface === "native" ? "in the confirmation window" : "on the card"}.`,
    1800,
  );
}

/**
 * Creates the sound and reading for newly opened prompts: plays the prompt tone by the prompt sound choice (`auto`:
 * only with a screen reader active) and, with prompt reading set to always, speaks queued prompts one at a time.
 */
export function createPromptAudio(deps: {
  core: CoreController;
  accessibility: Accessibility;
  settings: VoiceSettingsStore;
  player: Player;
  signal: Player;
  busy: () => boolean;
  owns: (session: string | null) => boolean;
}) {
  let generation = 0,
    playing = false;
  let currentAsk: string | null = null;
  const pending: { ask: Ask; expired: boolean; timer: ReturnType<typeof setTimeout> | null }[] = [];
  const clearPending = () => {
    for (const item of pending) if (item.timer !== null) clearTimeout(item.timer);
    pending.length = 0;
  };
  const { core, accessibility, settings, player, signal } = deps;
  const open = (id: string) => {
    const state = core.store.get();
    const ask = state.asks[id];
    if (ask === undefined) return false;
    const entry = ask.kind === "user_input" ? promptEntry(state, ask) : null;
    return (
      entry === null || statusOf(entry) === "open" || (statusOf(entry) === "" && inProgress(entry))
    );
  };
  const drain = async () => {
    if (playing || deps.busy()) return;
    // askOpened can precede the question's history entry (or a child-card event).
    // Leave that question queued until its own card arrives; other ready prompts can still play.
    const next = pending.findIndex(
      ({ ask, expired }) =>
        !open(ask.id) ||
        expired ||
        ask.kind !== "user_input" ||
        promptEntry(core.store.get(), ask) !== null,
    );
    const item = next < 0 ? undefined : pending.splice(next, 1)[0];
    if (!item) return;
    if (item.timer !== null) clearTimeout(item.timer);
    const { ask } = item;
    if (!open(ask.id) || accessibility.store.get().readPrompts !== "always") {
      void drain();
      return;
    }
    playing = true;
    currentAsk = ask.id;
    const mine = generation;
    try {
      const result = await core.run({
        type: "speech",
        request: { op: "speak", text: promptWords(core, ask), voice: settings.store.get().voice },
      });
      if (
        mine !== generation ||
        !open(ask.id) ||
        deps.busy() ||
        accessibility.store.get().readPrompts !== "always"
      )
        return;
      if (result.type === "speech" && result.result.kind === "speech") {
        const audio = Uint8Array.from(atob(result.result.audio), (c) => c.charCodeAt(0));
        await player.play(audio);
      }
    } catch {
      announce("Prompt audio unavailable.");
    } finally {
      playing = false;
      currentAsk = null;
      if (mine === generation) void drain();
    }
  };
  const arrived = async (ask: Ask) => {
    const mine = generation;
    const mode = accessibility.store.get().promptSound;
    let sound = mode === "on";
    if (mode === "auto") {
      try {
        const result = await core.run({ type: "speech", request: { op: "screenReader" } });
        sound =
          result.type === "speech" &&
          result.result.kind === "screenReader" &&
          result.result.active === true;
      } catch {
        /* Unknown reader state does not force a sound. */
      }
    }
    if (mine !== generation || !open(ask.id)) return;
    if (sound && accessibility.store.get().promptSound !== "off") {
      try {
        await signal.play(promptTone());
      } catch {
        announce("Prompt sound unavailable.");
      }
    }
    if (mine !== generation || !open(ask.id) || deps.owns(ask.session)) return;
    if (accessibility.store.get().readPrompts === "always") {
      const item: (typeof pending)[number] = { ask, expired: false, timer: null };
      pending.push(item);
      if (ask.kind === "user_input" && promptEntry(core.store.get(), ask) === null) {
        item.timer = setTimeout(() => {
          item.expired = true;
          void drain();
        }, ASK_UPDATE_WAIT_MS);
      }
      void drain();
    }
  };
  return {
    arrived,
    /** Reads queued prompts when dictation or voice chat has finished using the output. */
    resume: () => {
      void drain();
    },
    stop(): void {
      generation++;
      clearPending();
      if (playing) player.stop();
      signal.stop();
    },
    watch(): () => void {
      const seen = new Set(Object.keys(core.store.get().asks));
      const stop = core.listen((event) => {
        if (event.type === "askOpened" && !seen.has(event.ask.id)) {
          seen.add(event.ask.id);
          if (seen.size > 1000) seen.delete(seen.values().next().value ?? "");
          void arrived(event.ask);
        } else if (event.type === "callbackAnswered") {
          const index = pending.findIndex(
            ({ ask }) =>
              ask.kind === "user_input" &&
              ask.session === event.sessionId &&
              ask.id === `callback:${event.callbackId}`,
          );
          if (index >= 0) {
            const [item] = pending.splice(index, 1);
            if (item?.timer !== null && item?.timer !== undefined) clearTimeout(item.timer);
          }
        }
      });
      const unwatch = accessibility.store.subscribe(() => {
        if (accessibility.store.get().readPrompts === "never") {
          clearPending();
          if (playing) player.stop();
        }
      });
      const unlisten = core.store.subscribe(() => {
        if (currentAsk !== null && !open(currentAsk)) player.stop();
        void drain();
      });
      return () => {
        stop();
        unwatch();
        unlisten();
        generation++;
        clearPending();
        if (playing) player.stop();
        signal.stop();
      };
    },
  };
}
