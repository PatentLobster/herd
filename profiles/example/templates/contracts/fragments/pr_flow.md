## Pull request flow

- The change goes through a pull request on {repo}. Tickets look like {ticket_pattern}; name the
  branch by {branch_template}.
- Record the branch and the pull request with `herd item set {item} branch=… pr=…`.
- Keep the branch current with the default branch by {update}.
- `herd milestone draft` once the pull request is open; `herd milestone ready` once checks pass
  and the counted review threads are resolved.
