/** Typed API error. Serialized as `{error: {code, message}}` (protocols.md §4). */
export class ApiError extends Error {
  constructor(
    readonly status: number,
    readonly code: string,
    message: string,
    readonly headers?: Record<string, string>,
  ) {
    super(message);
    this.name = "ApiError";
  }
}

export const badRequest = (message: string, code = "INVALID_REQUEST") => new ApiError(400, code, message);
export const unauthenticated = (message = "Authentication required.", code = "UNAUTHENTICATED") =>
  new ApiError(401, code, message, { "WWW-Authenticate": 'Bearer realm="multiplex"' });
export const forbidden = (message: string, code = "FORBIDDEN") => new ApiError(403, code, message);
export const notFound = (message = "Not found.", code = "NOT_FOUND") => new ApiError(404, code, message);
export const conflict = (message: string, code = "CONFLICT") => new ApiError(409, code, message);

export function errorBody(code: string, message: string) {
  return { error: { code, message } };
}

export function errorResponse(err: ApiError): Response {
  return new Response(JSON.stringify(errorBody(err.code, err.message)), {
    status: err.status,
    headers: {
      "Content-Type": "application/json; charset=utf-8",
      "Cache-Control": "no-store",
      ...err.headers,
    },
  });
}
