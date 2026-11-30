# Debian ARM64 Agent Instructions

- Read `LLM_DEPLOY.md` before running or modifying the Debian ARM64 build/deploy workflow.
- Use only `bootstrap-sysroot.sh`, `build.sh`, and `deploy.sh` in this directory for Debian/Mobian glibc targets.
- Confirm the device IP, SSH user, and SSH port with the user before deployment when they are missing.
- Prefer SSH keys. Never request passwords in chat, hardcode passwords, or add secrets to scripts.
- Deployment requires an interactive TTY for remote `sudo`. If the agent cannot supply that TTY, stop after building and give the user the exact deploy command.
- Check `--status` and `--logs` first when investigating a live device.
- Validate every change with `bash -n` for shell scripts.
