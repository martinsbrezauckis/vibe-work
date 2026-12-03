/**
 * Validates the fields and file sizes Vibe Work can safely write for an own local skill.
 * Depends on the local-skill protocol view. Called by ownSkills and its Settings form.
 */
import type { LocalSkillView } from "../protocol/generated/skills_1";
import { plural } from "../features/settings/allowed/wording";

const NAME = /^[a-z0-9]+(?:-[a-z0-9]+)*$/;
const BODY_LIMIT = 256 * 1024;
const ASSET_LIMIT = 256 * 1024;
const ASSETS_LIMIT = 4 * 1024 * 1024;
const bytes = (text: string) => new TextEncoder().encode(text).length;
const kilobytes = (size: number) => Math.ceil(size / 1024);
const control = (value: string, allowBodyWhitespace: boolean) =>
  Array.from(value).some((character) => {
    const code = character.charCodeAt(0);
    return (
      (code < 32 && !(allowBodyWhitespace && (code === 9 || code === 10 || code === 13))) ||
      code === 127 ||
      (!allowBodyWhitespace && (code === 133 || code === 0x2028 || code === 0x2029))
    );
  });

/** Per-field validation messages for a local-skill draft. */
export interface OwnSkillValidation {
  name: string | null;
  description: string | null;
  body: string | null;
}

/** The same field errors the person sees before Save. */
export function validateOwnSkill(input: {
  name: string;
  description: string;
  body: string;
  reservedNames: readonly string[];
  existing: string | null;
}): OwnSkillValidation {
  const descriptionLength = Array.from(input.description).length;
  const name =
    input.name === ""
      ? "Give the skill a name."
      : input.name.length > 64 || !NAME.test(input.name)
        ? "Use lower-case letters, numbers and single hyphens, up to 64 characters."
        : input.existing !== input.name && input.reservedNames.includes(input.name)
          ? `A skill named “${input.name}” already exists. Choose another name.`
          : null;
  const description =
    input.description.trim() === ""
      ? "Describe when Vibe should use this skill."
      : descriptionLength > 1024
        ? `The description is ${String(descriptionLength)} characters; the limit is 1024.`
        : control(input.description, false)
          ? "Write one line of plain text for the description."
          : null;
  const body =
    input.body.trim() === ""
      ? "Add the instructions the skill gives Vibe."
      : input.body
            .trimStart()
            .replace(/^\ufeff/u, "")
            .trimStart()
            .startsWith("---")
        ? "Remove the --- block at the top. Name and description have their own fields."
        : control(input.body, true)
          ? "Remove control characters from the instructions."
          : bytes(input.body) > BODY_LIMIT
            ? `This skill is ${String(kilobytes(bytes(input.body)))} KB; the limit is 256 KB.`
            : null;
  return { name, description, body };
}

/** A local read can contain files the editor cannot safely round-trip. */
export function ownSkillReadOnlyReason(skill: LocalSkillView): string | null {
  if (skill.skippedPaths.length > 0)
    return `This skill has ${plural(skill.skippedPaths.length, "file")} the editor cannot show, so it cannot be changed here. Edit it in its folder.`;
  const bodyBytes = bytes(skill.body);
  if (bodyBytes > BODY_LIMIT)
    return `This skill is ${String(kilobytes(bodyBytes))} KB; the limit is 256 KB.`;
  const assets = Object.values(skill.assets);
  if (assets.length > 200)
    return `This skill has ${String(assets.length)} files; the limit is 200 files.`;
  for (const content of assets) {
    const size = bytes(content);
    if (size > ASSET_LIMIT)
      return `This skill is ${String(kilobytes(size))} KB; the limit is 256 KB.`;
  }
  const total = assets.reduce((sum, content) => sum + bytes(content), 0);
  if (total > ASSETS_LIMIT)
    return `This skill is ${String(kilobytes(total))} KB; the limit is 4096 KB.`;
  return null;
}
