# The dock

In the NativeShell preview, hover over the line to see Kumo and the current status.
The peek doesn't take the keyboard. Click the card or the strip between it and the
line to open the Chat field. Clicking the line itself does nothing; a touch or pen tap
on the line shows the peek. If the background connection fails, **Retry** on the
card and the first item in the tray menu retry the same connection.
On Windows the peek announces its status when it opens, and announces new completions
and failures while it stays open. It doesn't announce task titles.

To open Chat from the keyboard, double-tap the [shortcut](shortcut.md). You can
also press **Windows+B**, use the arrow keys to reach Kumochi in the notification
area (open the hidden-icons menu first if needed), then press **Shift+F10** or
the **Menu** key. Use the arrows and **Enter** to choose **Open Kumochi**,
**Dock position**, **Retry** when available, or **Quit**. None of these steps
focuses the peek. In Chat, the draft field is the only Tab stop for now. **Esc**
closes Chat and returns you to the previous window if you haven't switched away.
When you opened Chat from the notification area, that window is the taskbar.

The rest of this page describes the default shell.

The dock is a short line at the top center of your screen's work area. Move the pointer onto
it to open the peek: Kumo beside a small status panel, which shows Starting, Ready,
Reconnecting or Offline. The space between the line and the open peek keeps it open as you
move the pointer across. Move away from the dock, peek and gap to close it after a short
grace period. Opening the peek doesn't take focus from your current app. Pressing the line
does nothing for now.

The peek's buttons are **Chat…**, which opens the typing panel in the peek's place,
**Tasks…** and **Settings…**.

The thin band around the line takes clicks. The gap keeps the peek open on hover but doesn't
take clicks away from the app underneath.

The line itself has no label. Its status, Offline, **Check settings** and **Settings not
saved** show in the peek.

Use the tray menu to choose one of nine positions: top, middle or bottom, aligned left,
center or right. Kumochi saves this choice and restores it when you restart. A choice made
while disconnected moves the dock immediately and is sent when the background process reconnects.
If saving is refused, the dock returns to its saved position and shows **Check settings**.
Moving the dock from the tray closes any open Settings panel,
saving an active edit as if you had left the field.

If the taskbar or display work area changes, choose the position again to realign the dock.
Display-scale changes currently require restarting the shell.

If the background process can't be reached, the peek and tray offer Retry. Quit in the tray
shuts down both processes. Closing a panel alone doesn't quit.

While you hold [the shortcut](shortcut.md), the line turns the accent colour to show it's
listening. A double tap opens a small
typing box under the dock; [Esc](escape.md) or switching to another window hides it and keeps
your draft. Enter sends what you typed and the answer appears in the box. A message that can't
be sent stays there, with the reason. Switching away leaves your chosen window in front.
**[Tasks…](tasks.md)** opens stored conversations without changing where you type next.
**[Settings…](settings.md)** opens the name fields. Opening the typing box or Tasks closes
Settings, saving an active edit as if you had left the field.

If the status panel says **Check settings**, open **Settings…** for the full explanation and retry the
field that failed. A successful retry clears that notice.

If the status panel says **Settings not saved**, an edit couldn't be sent or failed validation.
Open **Settings…** to correct or cancel the edit; the draft stays there until you do.
