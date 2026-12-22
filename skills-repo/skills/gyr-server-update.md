---
name: gyr-server-update
description: Rebuild and restart gyr.service safely from inside Gyr without cutting off the reply.
category: Ops
tags: gyr, server, restart, systemd, update
---

# Gyr Server Update and Restart

Use these steps when updating `gyr.service` on MiniPC from inside Gyr:

1. Pull or verify the changes in `/home/admin/Projects/gyr`.
2. Rebuild TypeScript output:
   ```bash
   cd /home/admin/Projects/gyr/server && npm run build
   ```
3. Verify the compiled file in `dist/` (for example, `dist/harness/runtime.js`) contains the expected change.
4. Restart `gyr.service` detached so the current reply finishes first:
   ```bash
   systemd-run --user --on-active=2s systemctl --user restart gyr.service
   ```
5. After restart, confirm status:
   ```bash
   systemctl --user is-active gyr.service && systemctl --user status gyr.service --no-pager -n 5
   ```
