/** Base error for all Shinu SDK exceptions. */
export class ShinuError extends Error {
  constructor(message: string) {
    super(message);
    this.name = new.target.name;
    Object.setPrototypeOf(this, new.target.prototype);
  }
}

/** Raised when client configuration or request arguments are invalid. */
export class ShinuConfigError extends ShinuError {}

/** Raised when an exec NDJSON stream is malformed or ends without an exit event. */
export class ShinuStreamError extends ShinuError {}

/** Raised when the Shinu daemon responds with a non-2xx HTTP status. */
export class ShinuAPIError extends ShinuError {
  readonly statusCode: number;
  readonly serverMessage: string;
  readonly body: string | null;

  constructor(statusCode: number, serverMessage: string, body: string | null = null) {
    super(`HTTP ${statusCode}: ${serverMessage}`);
    this.statusCode = statusCode;
    this.serverMessage = serverMessage;
    this.body = body;
  }
}

/** HTTP 400 Bad Request. */
export class BadRequestError extends ShinuAPIError {}

/** HTTP 401 Unauthorized. */
export class AuthenticationError extends ShinuAPIError {}

/** HTTP 404 Not Found. */
export class NotFoundError extends ShinuAPIError {}

/** HTTP 405 Method Not Allowed. */
export class MethodNotAllowedError extends ShinuAPIError {}

/** HTTP 429 Too Many Requests (quota or rate limit exceeded). */
export class RateLimitError extends ShinuAPIError {}

/** HTTP 5xx Internal Server Error. */
export class ServerError extends ShinuAPIError {}

export function parseErrorMessage(
  rawText: string,
  statusCode: number,
): { message: string; body: string | null } {
  const trimmed = rawText.trim();
  if (!trimmed) {
    return { message: `request failed with status ${statusCode}`, body: null };
  }
  try {
    const parsed: unknown = JSON.parse(trimmed);
    if (
      typeof parsed === "object" &&
      parsed !== null &&
      "error" in parsed &&
      typeof (parsed as { error: unknown }).error === "string" &&
      (parsed as { error: string }).error.length > 0
    ) {
      return { message: (parsed as { error: string }).error, body: trimmed };
    }
  } catch {
    // Non-JSON error body; fall back to raw text.
  }
  return { message: trimmed, body: trimmed };
}

export function errorForStatus(statusCode: number, rawText: string): ShinuAPIError {
  const { message, body } = parseErrorMessage(rawText, statusCode);
  switch (statusCode) {
    case 400:
      return new BadRequestError(statusCode, message, body);
    case 401:
      return new AuthenticationError(statusCode, message, body);
    case 404:
      return new NotFoundError(statusCode, message, body);
    case 405:
      return new MethodNotAllowedError(statusCode, message, body);
    case 429:
      return new RateLimitError(statusCode, message, body);
    default:
      if (statusCode >= 500) {
        return new ServerError(statusCode, message, body);
      }
      return new ShinuAPIError(statusCode, message, body);
  }
}
