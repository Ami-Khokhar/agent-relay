# Malformed task and workflow text is refused before a codec can turn it into a 500

- Status: accepted
- Number until January 2027: D049

`POST /v1/tasks` measured `input` in bytes and resolved `cwd` with `os.path.realpath`; `POST /v1/workflows` measures each step input and resolves its `cwd` the same way. Both encode the caller's string. A JSON escape such as `"\ud800"` decodes to a lone surrogate, and a NUL in `cwd` makes `realpath` raise, so either reached the handler's blanket `except Exception` and answered `500 request_failed`. Task `input` now refuses text that is not UTF-8 as `400 invalid_input`, and both cwd resolvers refuse a NUL or a path that cannot be expressed as filesystem bytes as `400 invalid_cwd` before `realpath` sees it. Workflow validation also rejects a `foreach` item that is not UTF-8, because each item becomes a task input verbatim. Consequence: the documented 400 contract holds for malformed task input, step input, foreach items and cwd, and no task or run is created for it.
