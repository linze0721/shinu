"""Typed exception hierarchy for the Shinu Python SDK."""

from __future__ import annotations

import json
from typing import Any


class ShinuError(Exception):
    """Base exception for all Shinu SDK errors."""


class ShinuConfigError(ShinuError):
    """Raised when client configuration or request parameters are invalid."""


class ShinuStreamError(ShinuError):
    """Raised when an exec NDJSON stream is malformed or ends unexpectedly."""


class ShinuAPIError(ShinuError):
    """Raised when the Shinu daemon responds with a non-2xx HTTP status."""

    def __init__(
        self,
        status_code: int,
        message: str,
        *,
        body: str | None = None,
    ) -> None:
        self.status_code = status_code
        self.message = message
        self.body = body
        super().__init__(f"HTTP {status_code}: {message}")


class BadRequestError(ShinuAPIError):
    """HTTP 400 Bad Request."""


class AuthenticationError(ShinuAPIError):
    """HTTP 401 Unauthorized."""


class NotFoundError(ShinuAPIError):
    """HTTP 404 Not Found."""


class MethodNotAllowedError(ShinuAPIError):
    """HTTP 405 Method Not Allowed."""


class RateLimitError(ShinuAPIError):
    """HTTP 429 Too Many Requests (quota or rate limit exceeded)."""


class ServerError(ShinuAPIError):
    """HTTP 5xx Internal Server Error."""


_STATUS_ERROR_MAP: dict[int, type[ShinuAPIError]] = {
    400: BadRequestError,
    401: AuthenticationError,
    404: NotFoundError,
    405: MethodNotAllowedError,
    429: RateLimitError,
    500: ServerError,
}


def parse_error_message(raw_body: bytes, status_code: int) -> tuple[str, str | None]:
    """Extract the server error message from a JSON or plain-text error body."""
    if not raw_body:
        return f"request failed with status {status_code}", None

    text = raw_body.decode("utf-8", errors="replace").strip()
    if not text:
        return f"request failed with status {status_code}", None

    try:
        parsed: Any = json.loads(text)
    except ValueError:
        return text, text

    if isinstance(parsed, dict):
        error_field = parsed.get("error")
        if isinstance(error_field, str) and error_field:
            return error_field, text
    return text, text


def error_for_status(status_code: int, raw_body: bytes) -> ShinuAPIError:
    """Map an HTTP error response to the matching ShinuAPIError subclass."""
    message, body_text = parse_error_message(raw_body, status_code)
    error_cls = _STATUS_ERROR_MAP.get(status_code)
    if error_cls is None:
        error_cls = ServerError if status_code >= 500 else ShinuAPIError
    return error_cls(status_code=status_code, message=message, body=body_text)
