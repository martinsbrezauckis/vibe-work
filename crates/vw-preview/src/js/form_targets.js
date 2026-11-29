// A native form request aimed at a new context reaches Wry's URL-only popup callback without its POST body.
// Keep the browser's own submission and request guards by changing only that submission's target to this frame.
// This is a data-preservation convenience, not a boundary against page script that changes the form again.
// Included inside page_init.js, which defines NAME before this fragment.
/* global NAME */
/* exported sameTabForms */
const sameTabForms = (() => {
  let pending = null;
  // The native page world and the agent's isolated world have different JS globals but share DOM attributes.
  const marker = "data-vw-form-" + NAME.replace(/[^a-z0-9]/gi, "").toLowerCase();
  const originalSubmit = HTMLFormElement.prototype.submit;
  const namedFrame = (target) => {
    for (let view = window; ; ) {
      try {
        if (view.name === target || view.frames[target]) return true;
        if (view === view.parent) return false;
        view = view.parent;
      } catch {
        // Accepted limit: a cross-origin parent may own a named sibling frame we cannot inspect.
        // Leave that target to the browser so a legitimate sibling POST is not retargeted.
        return true;
      }
    }
  };
  const newContext = (target) => {
    if (!target) return false;
    const keyword = target.toLowerCase();
    if (keyword === "_blank") return true;
    if (["_self", "_parent", "_top"].includes(keyword)) return false;
    return !namedFrame(target);
  };
  const retarget = (form, submitter, event = null) => {
    if (!(form instanceof HTMLFormElement)) return;
    if (form.hasAttribute(marker)) {
      pending = { form, event };
      return;
    }
    const method = submitter?.hasAttribute("formmethod") ? submitter.formMethod : form.method;
    if (String(method).toLowerCase() !== "post") return;
    const override = submitter?.hasAttribute("formtarget");
    const element = override ? submitter : form;
    const attribute = override ? "formtarget" : "target";
    const target = element.getAttribute(attribute) || "";
    if (!newContext(target)) return;
    element.setAttribute(attribute, "_self");
    form.setAttribute(marker, "");
    pending = { form, event };
    // Restore the original target when this submission has been dispatched or cancelled.
    setTimeout(() => {
      if (element.getAttribute(attribute) === "_self") element.setAttribute(attribute, target);
      form.removeAttribute(marker);
    }, 0);
  };
  window.addEventListener("submit", (event) => retarget(event.target, event.submitter, event), true);
  HTMLFormElement.prototype.submit = function (...args) {
    retarget(this, null);
    return Reflect.apply(originalSubmit, this, args);
  };
  return {
    take: () => {
      const choice = pending;
      pending = null;
      return Boolean(choice && !choice.event?.defaultPrevented &&
        choice.form.hasAttribute(marker));
    },
  };
})();
