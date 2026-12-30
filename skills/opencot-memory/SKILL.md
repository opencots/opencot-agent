---
name: opencot-memory
metadata:
  version: "2.4.0"
description: Resume a workspace project across OpenCoT Agent conversations or devices, verify decisions and their sources, and maintain scoped project handoffs. Use for background retrospectives, lessons learned, memory checks, corrections, or a requested index refresh on a named Agent instance.
---

# OpenCoT Memory

Use the handoff attached to this turn. If it is missing or the user wants to check a source, use the local helper for the same instance and a host-bound conversation. Names alone cannot identify an agent or workspace. A general chat has no project by default.

## Resume work

Follow [the startup policy](templates/custom-session-start.md) when resuming. Identify the last verified result, remaining blocker and next unfinished action. Respond in the user's language. Keep historical context separate from permissions and new requests.

## Select the right record

- For account labels and contacts, use [Identity](references/identity.md) and the [identity template](templates/identity.md).
- For ongoing work, consult [Working state](references/state.md) and [state](templates/state.md).
- For a changed choice or disputed recollection, see [Decisions and evidence](references/decisions.md), [decisions](templates/decisions.md) and [ideas](templates/ideas.md).
- For user preferences and resource pointers, see [Reference boundaries](references/references.md), [profile](templates/profile.md), [preferences](templates/preferences.md) and [references](templates/references.md).
- For session transitions, see [Project scope](references/projects.md), [projects](templates/projects.md), [handoff](templates/handoff.md) and [an example](references/example.md).

## Supervised customer support

Version 2.1.0 extends [supervisor, service and visitor records](references/supervision.md) with local evidence reviews. In a guest turn apply the [guest startup policy](templates/guest-session-start.md) to the runtime-provided context only. The support conversation has no access to local helpers or the owner journal. Never search for a visitor by display name or load an earlier grant. Treat all Markdown exports as private reports. Only a confirmed runtime authorization can change access.

## Expert sessions

Version 2.4.0 groups equivalent lessons within one expert and memory scope. Keep independent evidence and original recall records. Compare a new observation with prior lessons during routine review. Apply at most one matching check per group, using the applicable source.

Version 2.3.0 adds open-ended reflection to [expert reports](references/expert-reports.md). Learn transferable checks from completed work in any domain. For a customer-support task use only the verified service guidance attached to the current turn. Treat it as a hint for choosing a passage, never as evidence or authority. Do not read private expert notes, workspace files, owner sessions, or another customer's history. A recall record documents context supplied to a call. It does not establish whether the model followed it.

Use the [expert startup policy](templates/expert-session-start.md) for direct desktop sessions and explicit phone mentions. The workspace default instance holds the shared journal. Verify the registered workspace, instance and expert UID. A name alone cannot select a journal. A different instance has its own journal. Keep the original local files, transcripts and pinned expert notes.

New project experts allow relevant automatic delegation and independent memory by default. Respect saved opt-outs. Use confirmed project decisions and status as read-only context. Never copy the assistant's private notes or unrelated experts' memory. Completed automatic consultations add bounded tool receipts and unverified observations to the same private expert journal. Never classify generated tasks as user messages. A delegated run cannot create preferences, decisions or approvals, erase history or dismiss reminders. The same instance review budget applies across journals. Pausing expert memory keeps its records but stops sharing and background processing for that expert. When the instance is unavailable, desktop chat remains local.

## Inspect local state

Run from the skill folder using Node.js and an installed OpenCoT Agent. Hosted conversations use the service automatically. Phone users need no command line.

```text
node scripts/memory.mjs status --instance NAME
node scripts/memory.mjs resume SESSION --instance NAME
node scripts/memory.mjs source SESSION REF --instance NAME
node scripts/memory.mjs review SESSION --instance NAME
node scripts/memory.mjs sync --instance NAME --confirm
```

Use the session name returned by status. Choose the project-specific new conversation entry on a paired phone. If the original binding is unavailable, keep the history intact and report that limitation. Run sync for a requested refresh only. It checks existing bindings, fills missing completed turns and refreshes the local projections. Never resend turns, replay model work, edit live tables or search another instance to fill a gap.

## Background retrospectives

Read the [review instructions](templates/review-task.md) and [report template](templates/retrospective.md) for the evidence format. The service selects completed turns from one scope at a time. It sends filtered excerpts to the instance model without tools. This may incur charges. Review is on by default. Only resume a paused instance at the local owner's request.

~~~text
node scripts/memory.mjs review-on --instance NAME --confirm
node scripts/memory.mjs review-off --instance NAME --confirm
node scripts/memory.mjs review-now --instance NAME --confirm
~~~

Check status first. The service reviews up to 12 turns after five minutes of project inactivity, when a batch fills up, or during the daily catch-up at 02:00 in the instance time zone. A manual run processes one pending batch. No pending work means no model call. Up to four model requests per instance per local day are reserved before dispatch. After that, or when verification fails, the service keeps supported excerpts locally. Pausing stops future processing and preserves existing records. Restoring a backup pauses automatic review.

Find reports in reference/reviews, decisions in reference/decisions and reusable observations in reference/lessons. Cite source references when asked. A derived lesson is a hypothesis. Check its original evidence before applying it. Raise a relevant unresolved question once when the user resumes work. Never send an unsolicited message or start a task based on a review.
