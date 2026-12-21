import type { FrontmatterValue } from "./core.js";
import { callRustProtocol } from "./rust-core.js";
import {
  expectBoolean,
  expectExactKeys,
  expectObject,
  expectSingleKey,
  expectString,
} from "./wire.js";

export class GitCommitMessageError extends Error {
  readonly code: string;
  readonly line: number | null;

  constructor(code: string, message: string, line: number | null = null, options?: ErrorOptions) {
    super(message, options);
    this.name = "GitCommitMessageError";
    this.code = code;
    this.line = line;
  }
}

export interface GitCommitMessage {
  readonly subject: string;
  readonly authoredMetadata: Readonly<Record<string, FrontmatterValue>>;
  readonly effectiveFrontmatter: Readonly<Record<string, FrontmatterValue>>;
  readonly body: string;
  readonly hasEnvelope: boolean;
  readonly sourceDigest: string;
  readonly parsedDigest: string;
}

export interface GitCommitOptions {
  readonly requireEnvelope?: boolean;
  readonly rustCore?: string;
  readonly signal?: AbortSignal;
}

const INVALID_KEYS = ["code", "message", "line"] as const;
const MESSAGE_KEYS = [
  "subject",
  "authored_metadata",
  "effective_frontmatter",
  "body",
  "has_envelope",
  "source_digest",
  "parsed_digest",
] as const;

function protocolOptions(options: { readonly rustCore?: string; readonly signal?: AbortSignal }) {
  return {
    ...(options.rustCore === undefined ? {} : { rustCore: options.rustCore }),
    ...(options.signal === undefined ? {} : { signal: options.signal }),
  };
}

function decodeProtocol<T>(operation: string, fn: () => T): T {
  try {
    return fn();
  } catch (error) {
    if (error instanceof GitCommitMessageError) {
      throw error;
    }
    const detail = error instanceof Error ? error.message : String(error);
    throw new GitCommitMessageError(
      "GIT_MESSAGE_PROTOCOL",
      `okf-core __git-commit returned an invalid ${operation} response: ${detail}`,
      null,
      { cause: error },
    );
  }
}

function throwInvalid(raw: unknown): never {
  const item = expectObject(raw, "invalid");
  expectExactKeys(item, INVALID_KEYS, "invalid");
  const code = expectString(item.code, "invalid.code");
  const message = expectString(item.message, "invalid.message");
  const rawLine = item.line;
  if (rawLine !== null && (typeof rawLine !== "number" || !Number.isSafeInteger(rawLine) || rawLine < 1)) {
    throw new GitCommitMessageError(
      "GIT_MESSAGE_PROTOCOL",
      "invalid.line must be a positive integer or null",
    );
  }
  throw new GitCommitMessageError(code, message, rawLine);
}

export async function validateGitCommitMessage(
  source: string,
  options: GitCommitOptions = {},
): Promise<GitCommitMessage> {
  const requireEnvelope = options.requireEnvelope ?? false;
  const result = await callRustProtocol(
    "__git-commit",
    {
      parse: {
        source,
        require_envelope: requireEnvelope,
      },
    },
    protocolOptions(options),
  );
  return decodeProtocol("parse", () => {
    const variant = expectSingleKey(result, ["message", "invalid"] as const, "__git-commit");
    if (variant === "invalid") {
      throwInvalid(result.invalid);
    }
    const message = expectObject(result.message, "message");
    expectExactKeys(message, MESSAGE_KEYS, "message");
    const subject = expectString(message.subject, "message.subject");
    if (
      subject.startsWith("\uFEFF") ||
      subject.trim() === "" ||
      subject.includes("\n") ||
      subject.includes("\r")
    ) {
      throw new GitCommitMessageError(
        "GIT_MESSAGE_PROTOCOL",
        "message.subject must be a non-empty single line without a leading UTF-8 BOM",
      );
    }
    const hasEnvelope = expectBoolean(message.has_envelope, "message.has_envelope");
    const authoredMetadata = Object.freeze({
      ...(expectObject(message.authored_metadata, "message.authored_metadata") as Readonly<
        Record<string, FrontmatterValue>
      >),
    });
    const effectiveFrontmatter = Object.freeze({
      ...(expectObject(
        message.effective_frontmatter,
        "message.effective_frontmatter",
      ) as Readonly<Record<string, FrontmatterValue>>),
    });
    if (!hasEnvelope && Object.keys(authoredMetadata).length > 0) {
      throw new GitCommitMessageError(
        "GIT_MESSAGE_PROTOCOL",
        "authored_metadata cannot be non-empty when has_envelope is false",
      );
    }
    if (requireEnvelope && !hasEnvelope) {
      throw new GitCommitMessageError(
        "GIT_MESSAGE_PROTOCOL",
        "__git-commit returned plain message when requireEnvelope was true",
      );
    }
    const conceptType = Object.hasOwn(effectiveFrontmatter, "type")
      ? effectiveFrontmatter.type
      : undefined;
    if (typeof conceptType !== "string" || conceptType.trim() === "") {
      throw new GitCommitMessageError(
        "GIT_MESSAGE_PROTOCOL",
        "effective_frontmatter must contain a non-empty string 'type'",
      );
    }
    return Object.freeze({
      subject,
      authoredMetadata,
      effectiveFrontmatter,
      body: expectString(message.body, "message.body"),
      hasEnvelope,
      sourceDigest: expectString(message.source_digest, "message.source_digest"),
      parsedDigest: expectString(message.parsed_digest, "message.parsed_digest"),
    });
  });
}

export async function parseGitCommitMessage(
  source: string,
  options: { readonly rustCore?: string; readonly signal?: AbortSignal } = {},
): Promise<GitCommitMessage> {
  return validateGitCommitMessage(source, options);
}

export async function formatGitCommitMessage(
  message: Pick<GitCommitMessage, "subject" | "authoredMetadata" | "body" | "hasEnvelope">,
  options: { readonly rustCore?: string; readonly signal?: AbortSignal } = {},
): Promise<string> {
  if (!message.hasEnvelope && Object.keys(message.authoredMetadata).length > 0) {
    throw new GitCommitMessageError(
      "GIT_MESSAGE_ENVELOPE",
      "authoredMetadata cannot be non-empty when hasEnvelope is false",
    );
  }
  const result = await callRustProtocol(
    "__git-commit",
    {
      format: {
        subject: message.subject,
        authored_metadata: message.authoredMetadata,
        body: message.body,
        has_envelope: message.hasEnvelope,
      },
    },
    protocolOptions(options),
  );
  return decodeProtocol("format", () => {
    const variant = expectSingleKey(result, ["text", "invalid"] as const, "__git-commit");
    if (variant === "invalid") {
      throwInvalid(result.invalid);
    }
    return expectString(result.text, "text");
  });
}
