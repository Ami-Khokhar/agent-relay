# A Bearer value is refused by shape, not by length alone

- Status: accepted
- Number until January 2027: D065

Narrowing the Bearer pattern to 16+ token characters stopped a prose mention ("Bearer auth") being refused, but it also let short or punctuation-bearing credentials ("Authorization: Bearer abc123", a 12-character custom token) through into a public issue draft. A Bearer value is now refused when it is at least 16 token characters or when its token-shaped run contains a digit or symbol; a short all-letter value cannot be told apart from the surrounding sentence and is not caught. The relay's own `token_urlsafe(32)` is caught by both rules. Consequence: the DESIGN.md promise is narrower than "any credential-shaped prose is rejected", and a documented limitation accompanies the threshold rather than a general promise.
