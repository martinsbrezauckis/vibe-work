// Bounded form label/context discovery for the shared page scripts. Depends on common.js helpers;
// used by observation, labelOf and form prioritization. Context never reads input values.
/* global CARD_META, LOCAL_CARD, LOCAL_ONE_TIME, LOCAL_ONE_TIME_GLUED, LOCAL_SECURITY, OTP_META, REQ, clip, fieldLabelText, foldWords, hideKeys, matches, secretKind, vaultFilled, visible -- Shared script helpers. */
/* exported formControl, nearbyLabel, controlSearchText, labelledToggle, labelledSubmit, personOnlyKind, cardOrPinField */
const labelledToggle = el => el.localName === "label" && el.control &&
  matches(el.control, 'input[type=checkbox],input[type=radio]') ? el.control : null;
// Native label activation also reaches a hidden submitter, without a role or pointer cursor on its label.
const labelledSubmit = el => el.localName === "label" && el.control &&
  ["submit", "image"].includes(el.control.type) ? el.control : null;
// A shadow label can be an empty slot in DOM text while its assigned content is the visible label.
/* exported renderedLabelText */
const renderedLabelText = el => {
  const text = el.innerText || el.textContent || "";
  if (text.trim()) return text;
  const slots = el.localName === "slot" ? [el] : Array.from(el.querySelectorAll("slot"));
  return slots.map(slot => slot.assignedNodes({flatten:true}).map(node => node.textContent || "").join(" ")).join(" ");
};
const FORM_CONTROLS = 'input:not([type=hidden]),textarea,select,[role=textbox],[role=searchbox],[role=combobox],' +
  '[role=checkbox],[role=radio],[role=switch],[role=slider],[contenteditable=""],[contenteditable=true],[contenteditable=plaintext-only]';
const formControl = el => matches(el, FORM_CONTROLS) || Boolean(labelledToggle(el));

// Many forms put an unassociated label in one column and a custom widget in the next. Only a small
// preceding label/legend in the same local row is eligible; never borrow another field's own label, also not an
// unassociated one that shares a preceding row with that row's own control.
const nearbyLabelText = el => {
  let fallback = '';
  for (let cur = el, depth = 0; cur && depth < 6; cur = cur.parentElement, depth += 1) {
    if (matches(cur, 'form,main,article,body,nav')) break;
    const sibling = cur.previousElementSibling;
    if (sibling) {
      const labels = sibling.matches('label,legend') ? [sibling] : sibling.querySelectorAll('label,legend');
      if (labels.length === 1) {
        const label = labels[0];
        if (!label.control && !label.querySelector('input,select,textarea') && visible(label) &&
          (sibling === label || !sibling.querySelector(FORM_CONTROLS)))
          return String(label.innerText || label.textContent || '');
      }
      if (!fallback && !labels.length && sibling.children.length <= 1 &&
          !sibling.matches('input,button,select,textarea,a') && !sibling.querySelector('input,button,select,textarea,a') && visible(sibling)) {
        const text = (sibling.innerText || sibling.textContent || '').trim();
        if (text.length <= 160) fallback = text;
      }
    }
    if (cur.localName === 'fieldset') {
      const legend = cur.querySelector(':scope > legend');
      return legend && visible(legend) ? String(legend.innerText || legend.textContent || '') : '';
    }
  }
  return fallback;
};
const nearbyLabel = el => clip(nearbyLabelText(el), 160);

// The built-in twin of the Chrome Control helper's sign-in target rule (broker/src/bidi/protected-field.js, vault target):
// which fields only the person completes. PIN words are whole words after folding (the helper lists the same ones);
// the Chinese, Japanese and Korean word counts anywhere, as those scripts put no spaces between words.
const PIN_WORDS = ["pin", "geheimzahl", "geheimnummer", "número secreto", "codice segreto", "пин", "pincode", "cardpin", "pinnumber"].map(foldWords);
// Helper protected-field.js CARD, CARD_SIGN_IN and SECURITY at 73ea3106e01286faf1605619715ff98d09a0627d.
const LOGIN_CARD = [
  "card number", "cardnumber", "credit card number", "creditcardnumber",
  "card num", "cardnum", "creditcardnum",
  "card no", "cardno", "creditcardno", "cc number", "ccnumber",
  "cc num", "ccnum", "pan", "cardpan",
  "primary account number", "primaryaccountnumber", "primary account num",
  "primaryaccountnum", "primary account no", "primaryaccountno",
  "cardholder name", "cardholdername", "card holder name",
  "name on card", "name on the card", "nameoncard",
  "cvc", "cvv", "csc",
  "exp", "exp date", "expdate", "expmm", "expyy", "expmonth", "expyear",
  "expiry", "expirydate", "expirymonth", "expiryyear",
  "expiration", "expirationdate", "expirationmonth", "expirationyear",
  "cardexp", "ccexp", "ccexpiry", "ccexpiration",
  "valid thru", "validthru", "valid through", "validthrough",
  "mm yy", "mmyy", "mm yyyy", "mmyyyy",
  "card expiry", "card expiration",
  "kartes numurs", "kartes numuru", "kartes nr", "derīguma termiņš",
  "derīguma termiņu", "kortelės numeris", "kortelės numerį", "kaardi number",
  "kaardinumber", "kartennummer", "kreditkartennummer", "prüfnummer",
  "kartenprüfnummer", "numéro de carte", "numéro de la carte", "cryptogramme",
  "número de tarjeta", "número de la tarjeta", "номер карты", "номер карточки",
  "cardcvv", "cardcvc", "cardcsc", "cardexpiry",
  "cardexpiration", "card verification number", "card verification code", "cvn",
  "security code", "drošības kods", "drošības kodu", "saugos kodas",
  "turvakood", "sicherheitscode", "code de sécurité", "código de seguridad",
  "код безопасности", "securitycode"
].map(foldWords);
const PIN_GLUED = ["暗証番号"].map(word => foldWords(word).trim());
// A source is folded the way the helper folds it: diacritics and invisible characters dropped; a word ends at "_", at a digit
// after a letter, at a case change and where Latin letters meet another script ("PIN码" is "pin 码", "cardPin" is "card pin").
const protectedWords = value => String(value || "").replace(/[\u00AD\u200B-\u200D\u2060\uFEFF]/g, "").normalize("NFD").replace(/\p{M}+/gu, "")
  .replace(/([A-Za-z0-9\u00C0-\u024F\u1E00-\u1EFF])(?=[^\P{L}A-Za-z\u00C0-\u024F\u1E00-\u1EFF]|[^\P{N}0-9])/gu, "$1 ")
  .replace(/([^\P{L}A-Za-z\u00C0-\u024F\u1E00-\u1EFF]|[^\P{N}0-9])(?=[A-Za-z0-9\u00C0-\u024F\u1E00-\u1EFF])/gu, "$1 ")
  .replace(/([a-z0-9])([A-Z])/g, "$1 $2").replace(/([A-Z]+)([A-Z][a-z])/g, "$1 $2").replace(/([A-Za-z])([0-9])/g, "$1 $2")
  .replace(/[^\p{L}\p{N}]+/gu, " ").toLowerCase();
const PERSON_ONLY_LIMIT = 20000;
// What a field is, for a sign-in or a private capture, whatever its input type (a PIN or security code is often a
// password-type box): "card" (a card number, expiry phrase or security code, or any cc-* autocomplete), "pin", "code" (a
// one-time code or password, in a listed language), "unchecked" (a source longer than PERSON_ONLY_LIMIT characters cannot be
// checked) or "" for any other field. Name, id, aria-label, placeholder, test id, <label>s and nearby text are each folded on
// their own and read twice, as written and in lower case ("CvV", "PassWord"); either reading counts. Whole words only:
// card_cvv, cvv2, pin_code and pinCode count, pinterest_password and shopping_password do not.
const personOnlyKind = (el, signIn = false) => {
  if (!["input", "textarea", "select"].includes(el.localName) && !el.isContentEditable) return "";
  const auto = String(el.getAttribute("autocomplete") || "").toLowerCase();
  if (/\bcc-/.test(auto)) return "card";
  const sources = ["name", "id", "aria-label", "placeholder", "data-testid"].map(name => String(el.getAttribute(name) || ""));
  if (signIn) sources.push(String(el.getAttribute("title") || ""));
  sources.push(fieldLabelText(el, PERSON_ONLY_LIMIT + 1, signIn), nearbyLabelText(el));
  if (sources.some(source => source.length > PERSON_ONLY_LIMIT)) return "unchecked";
  const texts = [sources.map(protectedWords), sources.map(source => protectedWords(source.toLowerCase()))].map(parts => ` ${parts.join(" ")} `);
  const has = (text, phrases) => phrases.some(phrase => text.includes(phrase));
  if (texts.some(text => signIn ? has(text, LOGIN_CARD) : CARD_META.test(text) || has(text, LOCAL_CARD) || has(text, LOCAL_SECURITY))) return "card";
  if (texts.some(text => has(text, PIN_WORDS) || PIN_GLUED.some(word => text.includes(word)))) return "pin";
  // A listed phrase also counts written as one word ("einmalpasswort"); the glued Chinese, Japanese and Korean ones count anywhere.
  const code = text => OTP_META.test(text) || has(text, LOCAL_ONE_TIME) || LOCAL_ONE_TIME_GLUED.some(word => text.includes(word)) ||
    LOCAL_ONE_TIME.some(phrase => text.includes(` ${phrase.trim().replace(/ /g, "")} `));
  return /\bone-time-code\b/.test(auto) || texts.some(code) ? "code" : "";
};
// A card number, expiry or security code, or a PIN (the person's own values): one-time codes are ordinary fields.
const cardOrPinField = el => ["card", "pin", "unchecked"].includes(personOnlyKind(el));

const controlSearchText = original => {
  const el = labelledToggle(original) || original;
  if (!formControl(el)) return '';
  const parts = [fieldLabelText(el), el.getAttribute('placeholder'), nearbyLabel(el)];
  if (el.localName === 'select' && !vaultFilled(el) && !secretKind(el)) {
    // Selected text is already the readable value. Also find by its underlying value, or by an
    // offered option beyond the short preview. Only matching display evidence crosses the cap.
    const options = Array.from(el.options || []).filter(option => !option.hidden &&
      !option.closest('[hidden]') && getComputedStyle(option).display !== 'none');
    parts.unshift(...options.filter(option => option.selected).map(option => option.value));
    if (typeof REQ.find === 'string') {
      const needle = REQ.find.toLowerCase();
      const option = options.find(option => String(option.label || option.text).toLowerCase().includes(needle));
      if (option) parts.unshift(clip(option.label || option.text, 300));
    }
  }
  // React-select places its placeholder and selected display value next to its empty text input.
  // These selectors describe display nodes, not a container's entire text or hidden options.
  if (el.getAttribute('role') === 'combobox') {
    const root = el.getRootNode();
    for (const id of String(el.getAttribute('aria-describedby') || '').split(/\s+/).filter(Boolean).slice(0, 4)) {
      const target = root.getElementById?.(id);
      if (target && visible(target)) parts.push(target.innerText || target.textContent);
    }
    for (let up = el.parentElement, depth = 0; up && depth < 3; up = up.parentElement, depth += 1) {
      if (matches(up, 'form,main,body') || up.querySelectorAll('input').length !== 1) break;
      for (const display of Array.from(up.querySelectorAll(
        '[class*="__single-value"],[class*="-singleValue"],[class*="__placeholder"],[class*="-placeholder"]')).slice(0, 8)) {
        if (visible(display)) parts.push(display.innerText || display.textContent);
      }
    }
  }
  return clip(hideKeys([...new Set(parts.filter(Boolean))].join(' '), el), 600);
};
