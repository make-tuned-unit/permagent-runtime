/** Read the JSON payload sent to a mocked API endpoint. */
export function parseRequestBody(request?: RequestInit): unknown {
  if (typeof request?.body !== 'string') throw new Error('Expected a JSON string request body');
  return JSON.parse(request.body);
}
