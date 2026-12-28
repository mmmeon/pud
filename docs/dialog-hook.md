# The question dialog as a card

When an agent asks with Claude Code's own dialog (`AskUserQuestion`), the session waits and `pud send` and `pud answer` type
nothing into it. With this hook the same question also goes up as a card (`pud card`), for as long as the dialog is on
screen. The first answer wins, at the keyboard or with `pud answer`, from a phone too.

In Claude Code's `settings.json`:

```json
{
  "hooks": {
    "PermissionRequest": [
      {
        "matcher": "AskUserQuestion",
        "hooks": [{ "type": "command", "command": "pud card --hook", "timeout": 86400 }]
      }
    ]
  }
}
```

`timeout` is in seconds. After it the card comes down and the dialog stays; without it, that is after ten minutes.

- **What it answers:** this dialog and nothing else. It lets every other tool and event go, whatever the matcher says, so no permission
  prompt can be answered through it.
- **What gets a card:** one question with one choice of two to four answers, of at most 80 characters each. Several questions, more than
  one choice or a longer label stay in the terminal only. "Type something else" is there only too.
  Previews are not on the card, nor are descriptions that do not fit; the card says so.
- **What the agent sees:** the label, and behind it `(chosen on a pud card, not at the keyboard; this approves nothing)`. Any agent of this
  user can send such an answer, so it is no approval of what needs the owner's.
- **The card goes** when the question is answered at the keyboard, dismissed or timed out, or the session ends, within a second.
  It replaces a card that the session had up. Of several questions asked at once in separate calls, the last has the card. When a
  question that gets no card was already waiting behind it, the card of the first can stay up until that one is over; an answer
  to it is then reported as taken, and Claude Code ignores it.
- **When it fails** it prints nothing, exits 0 and says why on stderr, and the dialog is as without it. A pud that is missing or too
  old to know it changes nothing either: Claude Code does not read exit code 2 as a refusal on this event (tried).
- **Where cards are not seen**, as in a claudejail session, neither are these (`pud --help`, card).

As in <https://code.claude.com/docs/en/hooks>, read 2026-12-27, and tried with Claude Code 2.1.358: the hook runs while the dialog is on
screen; `decision.behavior: "allow"` with `updatedInput` holding the questions and `answers` closes it; Escape sends the hook
TERM; an answer at the keyboard does not, so the hook watches the session's file; what it prints too late is ignored. The time limit was tried too: the card goes and the dialog stays.
