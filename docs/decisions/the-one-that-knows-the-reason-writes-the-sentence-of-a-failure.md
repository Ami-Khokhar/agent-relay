# The one that knows the reason writes the sentence of a failure

- Status: accepted

A command printed only the code word of a refusal, such as `unknown_agent`, and dropped the sentence that Relay sent with it. A table of texts in the command line would know less than Relay, and the answers over HTTP and MCP would stay bare. So the part of Relay that refuses writes one sentence into `message`: what failed, with the real value, and what to do next. The command line and the MCP tools pass it on and add nothing to it, except when Relay cannot answer. They drop an answer that contains the credential. Programs compare `error` and the HTTP status, which stay as they are, and never `message`. A sentence never holds a token or the content of a prompt, and a worker reads only the agents that it may use. `relay_unreachable` also stays the code word of an artifact service that does not run, and its sentence says so.
