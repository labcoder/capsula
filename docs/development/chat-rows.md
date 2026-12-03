# Chat rows

`shell-core::threads::chat` projects one member of `Threads::bounded_pair()` for the
conversation list. `Threads` owns the selection, requests, cursors, and the window of up to
200 stored events and 128 KiB of event text. `ChatRows` contains only ordered keys, row
kinds, and facts. Read stored text from the event identified by its key and preview text
from the current run; neither is copied into this module.

## Updating the list

Call `ChatRows::update` after applying history or preview changes, before using list
indices. Text growth alone doesn't change the mapping and doesn't need an update.
Reproject after settings or a thread-list reply if it confirms the selected thread.
The caller supplies its local calendar conversion so daylight-saving changes
don't change event order. A day gets one key across page boundaries. Drawing groups,
issue cards, task deletion notices and screen notes use the identities already in
`Threads`. Loading and failed page reads use their own keys, separate from the task
list's reads. A disconnected, unselected, deleting or exhausted history is unavailable.
An empty page alone does not prove a thread exists: the store also returns it for a
missing thread. Use the known main thread, a fresh thread row or the committed Clear.

The preview keeps its run key as text grows. While provisional it hides only that run's
saved assistant segments, and it is not appended to an evicted tail. When `Threads` has
proof from a tail-reaching read requested after the run settled, `update` returns an
`AnswerHandoff` to the newest saved assistant event for that run. The list can rekey the
preview to that event before diffing; other segments have distinct event keys.

Delivery and cause come from the stored event. A held-screen attachment is not a receipt.
The caller supplies an independent receipt and current repeat decision by event ID, or
leaves both absent. This module does not admit a retry or infer a run outcome from a saved
assistant segment.

## Keeping the place

`Tail` says whether the window reaches the newest event, or is not yet known.
`Reading` is the user's intent.
Follow only when both say to follow. Pass scrolling intent and the reached edge separately
to `Threads::chat_scrolled`; a reader near the last loaded row is still reading. Latest
sets the caller's intent back to following and calls `Threads::latest_chat`, which reads the
newest page directly and retires any older in-flight page without freeing its slot early.
On send, use Latest if the tail is evicted or report `Following` with the `Inside` edge
otherwise. A reader who supplies an anchor keeps the current window; a contiguous tail
update can still land without disturbing their place if it needs no eviction.

Capture `Mapping` when asking the host to measure a list index; a changed row-key sequence
or history revision invalidates it. The host also checks that the surface and layout width
still match. `measured_anchor` accepts a current index and returns a retained event ID and
offset; for a non-message row it snaps to the nearest stored message. If the event is
evicted, there is no anchor to restore.

The greeting appears only for a confirmed empty history. An empty first page for a known
thread and a committed Clear are confirmation; a failed read is not. Pass the pending
Clear's thread in `RunPreview` to suppress the greeting until the outcome. On commit, the
run owner drops cleared output before the projection is updated. A hidden chat remembers
the confirmation until there is new activity on the main thread or the connection resets.
Clear invalidates the history revision, so late pages and measurements cannot bring its
old rows back.
