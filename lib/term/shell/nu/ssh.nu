# `ssh` for the nushell integration: carries the terminal's terminfo entry to
# the host (see ../ssh/ssh.sh). The terminal has nu read this file after
# tern-integration.nu, unless KITTY_SHELL_INTEGRATION has no-ssh, so it stands
# in for an `ssh` the user's own files define. Windows has no sh to run that
# with, and its ssh shares no connections: there, ssh runs with
# TERM=xterm-256color when TERM is the terminal's own, whose entry hosts don't
# have.

const __tern_ssh_script = path self ../ssh/ssh.sh

def --wrapped ssh [...args] {
	if $nu.os-info.name == "windows" {
		if $env.TERM? == "xterm-kitty" {
			with-env {TERM: "xterm-256color"} {
				^ssh -o "SendEnv COLORTERM TERM_PROGRAM TERM_PROGRAM_VERSION" ...$args
			}
		} else {
			# Another terminal's TERM is not this command's to change.
			^ssh ...$args
		}
	} else if ($__tern_ssh_script | path exists) {
		^sh $__tern_ssh_script ...$args
	} else {
		^ssh ...$args
	}
}
