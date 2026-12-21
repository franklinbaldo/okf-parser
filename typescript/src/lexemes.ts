export type LexemeKind = "string" | "boolean" | "integer" | "number" | "date" | "datetime";

const INTEGER_RE = /^[+-]?[0-9]+$/u;
const NUMBER_RE = /^[+-]?(?:(?:[0-9]+(?:\.[0-9]*)?)|(?:\.[0-9]+))(?:[eE][+-]?[0-9]+)?$/u;
const DATE_RE = /^([0-9]{4})-([0-9]{2})-([0-9]{2})$/u;
const DATETIME_RE = /^([0-9]{4})-([0-9]{2})-([0-9]{2})[Tt]([0-9]{2}):([0-9]{2})(?::([0-9]{2})(?:\.([0-9]+))?)?(?:[Zz]|[+-]([0-9]{2}):([0-9]{2}))?$/u;

function isLeapYear(year: number): boolean {
  return year % 4 === 0 && (year % 100 !== 0 || year % 400 === 0);
}

function isCalendarDate(year: number, month: number, day: number): boolean {
  if (year < 1 || month < 1 || month > 12 || day < 1) return false;
  const days = [31, isLeapYear(year) ? 29 : 28, 31, 30, 31, 30, 31, 31, 30, 31, 30, 31];
  return day <= (days[month - 1] ?? 0);
}

export function isIsoDateLexeme(value: string): boolean {
  const match = DATE_RE.exec(value);
  return (
    match !== null &&
    isCalendarDate(Number(match[1]), Number(match[2]), Number(match[3]))
  );
}

export function isIsoDateTimeLexeme(value: string): boolean {
  const match = DATETIME_RE.exec(value);
  if (match === null) return false;
  if (!isCalendarDate(Number(match[1]), Number(match[2]), Number(match[3]))) return false;
  return (
    Number(match[4]) <= 23 &&
    Number(match[5]) <= 59 &&
    Number(match[6] ?? "0") <= 59 &&
    Number(match[8] ?? "0") <= 23 &&
    Number(match[9] ?? "0") <= 59
  );
}

export function classifyOne(value: string): LexemeKind {
  if (/^(?:true|false)$/iu.test(value)) return "boolean";
  if (INTEGER_RE.test(value)) return "integer";
  if (NUMBER_RE.test(value)) return "number";
  if (isIsoDateLexeme(value)) return "date";
  if (isIsoDateTimeLexeme(value)) return "datetime";
  return "string";
}

export function joinLexemeKind(left: LexemeKind, right: LexemeKind): LexemeKind {
  if (left === right) return left;
  if ((left === "integer" && right === "number") || (left === "number" && right === "integer")) {
    return "number";
  }
  if ((left === "date" && right === "datetime") || (left === "datetime" && right === "date")) {
    return "datetime";
  }
  return "string";
}

export function isAssignable(actual: LexemeKind, target: LexemeKind): boolean {
  if (target === "string" || actual === target) return true;
  if (target === "number") return actual === "integer";
  if (target === "datetime") return actual === "date";
  return false;
}

export function classifyLexemes(values: readonly string[]): LexemeKind {
  if (values.length === 0) return "string";
  let kind = classifyOne(values[0] ?? "");
  for (let index = 1; index < values.length; index += 1) {
    kind = joinLexemeKind(kind, classifyOne(values[index] ?? ""));
    if (kind === "string") return "string";
  }
  return kind;
}

export function canClassifyValue(value: string, kind: LexemeKind): boolean {
  return isAssignable(classifyOne(value), kind);
}

export function canClassifyAs(values: readonly string[], kind: LexemeKind): boolean {
  return values.every((value) => canClassifyValue(value, kind));
}
