// Captures one retained page ref for the native vault broker. No page exception or observation is returned.
// Depends on the isolated common prelude; called only by the optional agent vault module.
/* global ENV, REQ, collect, refOf, observedTarget, visible, secretKind, fieldMeta, fieldLabelText, nearbyLabel, foldWords */
(() => {
  __VW_COMMON__
  const reply = (status, value) => JSON.stringify({status, url: String(location.href), ...(value === undefined ? {} : {value})});
  try {
    if (!ENV) return reply("stale");
    const targets = collect().elements.filter(el => refOf(el) === REQ.ref && visible(el)
      && observedTarget(el, REQ.observedNode, REQ.observedName));
    if (targets.length !== 1) return reply("stale");
    const target = targets[0];
    // Protected payment fields and PINs are the person's values, never new vault entries. A password input and
    // ordinary visible key text still use this private path. Classify before reading the value.
    const isField = ["input", "textarea", "select"].includes(target.localName) || target.isContentEditable;
    const words = isField ? foldWords(`${fieldMeta(target)} ${fieldLabelText(target)} ${nearbyLabel(target)}`) : "";
    const pin = /\b(pin|pincode|geheimzahl|geheimnummer)\b/.test(words)
      || [" пин ", " 暗証番号 "].some(phrase => words.includes(phrase));
    if (secretKind(target) === "card" || pin) return reply("protected");
    // Read exactly the pointed input or text, never a label, attribute, sibling or surrounding page.
    const value = target.localName === "input" || target.localName === "textarea"
      ? String(target.value) : String(target.innerText ?? "");
    if (!value || new TextEncoder().encode(value).length > 4096) return reply("invalid");
    return reply("captured", value);
  } catch { return reply("unreadable"); }
})()
