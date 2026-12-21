import type { FrontmatterValue } from "./core.js";
import { callRustProtocol } from "./rust-core.js";
import { expectBoolean, expectObject, expectString } from "./wire.js";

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

function protocolOptions(options: { readonly rustCore?: string; readonly signal?: AbortSignal }) {
  return {
    ...(options.rustCore === undefined ? {} : { rustCore: options.rustCore }),
    ...(options.signal === undefined ? {} : { signal: options.signal }),
  };
}

function throwInvalid(raw: unknown): never {
  const item = expectObject(raw, "invalid");
  const code = expectString(item.code, "invalid.code");
  const message = expectString(item.message, "invalid.message");
  const rawLine = item.line;
  const line = rawLine === null || rawLine === undefined ? null : rawLine;
  if (line !== null && (typeof line !== "number" || !Number.isSafeInteger(line) || line < 1)) {
    throw new GitCommitMessageError(
      "GIT_MESSAGE_PROTOCOL",
      "invalid.line must be a positive integer or null",
    );
  }
  throw new GitCommitMessageError(code, message, line);
}

export async function validateGitCommitMessage(
  source: string,
  options: GitCommitOptions = {},
): Promise<GitCommitMessage> {
  const result = await callRustProtocol(
    "__git-commit",
    {
      parse: {
        source,
        require_envelope: options.requireEnvelope ?? false,
      },
    },
    protocolOptions(options),
  );
  if (Object.hasOwn(result, "invalid")) {
    throwInvalid(result.invalid);
  }
  const message = expectObject(result.message, "message");
  const hasEnvelope = expectBoolean(message.has_envelope, "message.has_envelope");
  const authoredMetadata = Object.freeze({
    ...(expectObject(message.authored_metadata, "message.authored_metadata") as Readonly<
      Record<string, FrontmatterValue>
    >),
  });
  const effectiveFrontmatter = Object.freeze({
    ...(expectObject(message.effective_frontmatter, "message.effective_frontmatter") as Readonly<
      Record<string, FrontmatterValue>
    >),
  });
  return Object.freeze({
    subject: expectString(message.subject, "message.subject"),
    authoredMetadata,
    effectiveFrontmatter,
    body: expectString(message.body, "message.body"),
    hasEnvelope,
    sourceDigest: expectString(message.source_digest, "message.source_digest"),
    parsedDigest: expectString(message.parsed_digest, "message.parsed_digest"),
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
      "GIT_MESSAGE_ENVELOPE_REQUIRED",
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
  if (Object.hasOwn(result, "invalid")) {
    throwInvalid(result.invalid);
  }
  return expectString(result.text, "text");
}
