# Quick reply

When the user writes while a turn runs, codado answers in a few words right away and the turn goes
on. Decided by the owner (2027-01-02): for every message sent during a turn, on by default, with an
off switch (`quick_reply` in config.toml; Settings › Session defaults › While codado works).

## What happens

1. The message waits in the queue as before (steer: the turn's next step; queue: after the turn).
   `Interrupt` starts a turn that answers by itself, so it gets no quick reply.
2. Beside the turn the actor sends one extra request (`crates/codado-daemon/src/quick_reply.rs`):
   the turn's own request (same builder, so the same system prompt, tools, model, effort and history:
   the provider's prompt cache covers it), then the message and a short instruction. Calls still
   running have a placeholder result, so the request is valid. At most 1 000 output tokens (4 000 when
   the model thinks), 60 seconds. A busy provider (429) or a dropped connection gets one more try within
   that time, through the provider's gate like the first.
3. The answer is stored with the message: `QueuedMessage.quick_reply` while it waits, then a
   `Part::QuickReply` of the user message. Restarts, forks, rewind and removing messages need nothing
   extra; compaction summarizes it with the message.
4. The turn's model reads the message and, below it, the reply with a note: the user has read this,
   do not repeat it, act on the message, correct the reply if it was wrong.

Only a person's messages get one: not those of agents, other sessions, the watchguard or the daemon,
and not in the hidden "Optimize prompt" sessions. Nothing is sent while only a compaction runs.

## It answers, it does nothing

- `tool_choice: none` where the provider documents it with tools present (DeepSeek, OpenAI;
  `tool_choice_none` in the provider profile). A tool call in the answer is ignored everywhere.
- It is no approval: a waiting permission prompt or question keeps waiting for the user.
- The instruction forbids saying that something asked for is done or checked.

## When the turn is faster

The turn never waits for the reply, and the reply shows whole or not at all:

| The turn, when the reply arrives | The reply |
|---|---|
| has not taken the message yet | shown with the queued message |
| took it, the step has said nothing yet | held until the step speaks or calls a tool |
| took it and went on to tools without a word | shown; the model is told at its next step |
| answered in text | dropped |
| ended, the message waits for the next turn | kept; the next turn is told |

## Several messages, edits, Stop

One request at a time per session. Messages within 300 ms share one. A message sent while a request is
out replaces it with one that covers all still unanswered messages; the reply goes under the last. An
edited queued message loses its reply and gets a new one. Stop, a shutdown and deleting the session
cancel the request.

A failure shows nothing and changes nothing (one line in the daemon's log).

## Cost

Counted in the session's totals and on the stored user message, so spend per provider is right. A
request cut off after the provider began to answer is counted as an estimate. The turn's own footer
counts its steps only.

## Limits

- The first step after a reply that came late changes the last few messages of the prompt, not the
  cached part before them.
- The request goes through the request gate (`gate.rs`) as a person's. A provider that takes one
  request at a time, as configured or learned, gets no quick replies: they would hold up the work.
