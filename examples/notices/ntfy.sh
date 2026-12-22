#!/bin/sh
# Forwards one herd notice to an ntfy topic: an example of a [notices] program
# (docs/reference/profile.md section 2, "[notices]"). herd ships no notifier; this is one
# you may copy and change.
#
# herd runs it once per notice, without a shell, and gives it the notice as JSON on
# standard input, in the shape of docs/reference/cli.md section 6. It reads the server and
# the topic from its arguments, since herd passes it no other environment than PATH, HOME,
# USER, LOGNAME and HERD_HOME:
#
#   [notices]
#   argv = ["/home/user/bin/herd-ntfy", "https://ntfy.sh", "a-long-random-topic"]
#
# Put a topic of your own in place of a-long-random-topic; this makes one:
#
#   openssl rand -hex 16
#
# Copy it out of the repository first (herd runs only a program outside repos_root and
# worktrees_root, owned by you and not writable by others), and make it executable:
#
#   install -m 0755 examples/notices/ntfy.sh ~/bin/herd-ntfy
#
# Anyone who knows a topic on a public server can read what is posted to it, and agents
# wrote parts of some notices: use a long random topic, or an ntfy server of your own. The
# script refuses the placeholder above and any topic shorter than 20 characters, so a copy
# left as it is posts nothing. It needs curl and jq.

set -eu

if [ "$#" -ne 2 ]; then
  echo "usage: $0 SERVER TOPIC  (the notice as JSON on standard input)" >&2
  exit 2
fi
server=${1%/}
topic=$2
if [ "$topic" = "a-long-random-topic" ] || [ "${#topic}" -lt 20 ]; then
  echo "$0: give a long random topic of your own, at least 20 characters, not the example's: openssl rand -hex 16 makes one" >&2
  exit 2
fi

notice=$(cat)
kind=$(printf '%s' "$notice" | jq -r '.kind // "notice"')
text=$(printf '%s' "$notice" | jq -r '.text // ""')
item=$(printf '%s' "$notice" | jq -r '.item // empty')

title="herd: $kind"
if [ -n "$item" ]; then
  title="$title ($item)"
fi

# ntfy's JSON publish: the topic and the text go in the body, never in the arguments.
jq -n --arg topic "$topic" --arg title "$title" --arg message "$text" \
  '{topic: $topic, title: $title, message: $message}' |
  curl -q --silent --show-error --fail --max-time 10 --proto '=http,https' -o /dev/null \
    -H 'Content-Type: application/json' --data-binary @- --url "$server"
