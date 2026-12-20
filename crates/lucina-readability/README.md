# Lucina readability

Lucina can call the read-only tool `readability` during drafting. Both the native tool loop and Secretary MCP use this crate. A native tool allowlist must include readability. MCP clients need read scope.

## Example

    {
      "text": "Hi Jo,\nI hope this email finds you well.\nI am writing to ask if we can meet on Friday.\nThe deadline is 15:00.",
      "protected": ["The deadline is 15:00."],
      "sample": "Hi Jo,\nCould we meet on Tuesday? Thanks for making time."
    }

The report identifies the generic opening on line 2 and the indirect request on line 3. Lucina can then propose the following draft.

> Hi Jo,
>
> Could we meet on Friday? The deadline is 15:00.

The tool returns measurements and advice. Lucina chooses edits in context. The tool never calls a model, reads a mailbox, edits the original, or sends anything. Existing approvals and exact-message handling stay in the mail flow.

## Inputs and limits

Supply plain text up to 64 KiB. Provide up to 32 exact protected passages totalling 64 KiB. Any line containing part of one is excluded. If a passage is missing the review fails. Common quote, reply, reference, signature and code markers are also skipped heuristically. Use explicit protected passages for content that must stay intact. The tool cannot guarantee factual equivalence of a model rewrite.

Use an optional author-provided sample of the same kind of writing. Each call computes a fresh profile. There is no stored training corpus. Draft and sample are ordinary tool inputs, subject to the host's data handling. Results and the built-in activity summary omit the raw text.

## Interpreting a comparison

Function word overlap measures the shared proportion of two normalized English function word distributions. It is omitted as a score (null) when either side has fewer than ten recognized words of this kind. Sentence length gap measures distance between distributions in words. Smaller gaps mean more similar lengths. Lines are treated as sentence boundaries, and greetings can count as short sentences. Small samples are flagged. These metrics cannot determine authorship, accuracy or how human a message sounds.
