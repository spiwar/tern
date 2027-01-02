# The nushell half of the terminal's shell integration.
#
# The terminal starts nu with `-e "source <this file>"`, which nu runs once
# it has read the user's own files (env.nu, config.nu, the autoload
# directories and, for a login shell, login.nu), just before its first
# prompt. Everything here is set up then, inside one block: all it leaves
# behind are the hooks, the prompt closures and the completer below, and
# `$env.__tern` (a record, which nu never passes to the programs it starts).
#
# What is written to the terminal:
#
#   OSC 133;A          the prompt is starting
#   OSC 133;B          the prompt has been printed
#   OSC 133;C          a command is starting; its output follows, with the
#                      command line, and what it runs when the command is
#                      written `^name`
#   OSC 133;D;<status> a command finished with <status>
#   OSC 7              the working directory, as a file:// URL; a drive path is
#                      file://host/C:/dir
#   OSC 2              the window title: the directory, or the running command
#   CSI 5 SP q         the cursor is a bar while the prompt is up
#   CSI 2 SP q         the cursor is a block while a command runs
#   CSI ? 1 l          the cursor keys are reset, before each prompt
#
# The marks are part of the prompt nu draws: the start in front of
# PROMPT_COMMAND, the end after the prompt indicator (whichever of the
# indicators the edit mode shows), so every redraw marks the prompt again.
# The prompt variables are the integration's own from the first prompt on;
# the user's are kept in `$env.__tern.user` and drawn inside the marks, and a
# prompt set later (by hand, or by an overlay) is taken over at the next
# prompt. nu's own marks, directory and title (`$env.config.shell_integration`
# osc133, osc7 and osc9_9, osc2) are turned off where the integration sends
# them instead: nu's command mark carries no command line. So is its reset of
# the cursor keys (reset_application_mode), which nu sends before the command
# is marked finished: there it reads as the command's own, and an interactive
# program's output gets no native view.
#
# `ssh` (ssh.nu, which gives the host a TERM it knows) and the ACP agent
# CLIs (acp.nu) are files of their own, which the terminal has nu read after
# this one only when they apply: a nu command can't be defined conditionally.
#
# `tern`'s command line completes through the Tern that started the shell,
# which names itself in TERN_EXE: the integration wraps nu's external
# completer (`$env.config.completions.external.completer`), handing every
# other command to the one the user set; and `?` at an empty prompt asks omp
# through it (a key binding: see below).
#
# Needs nushell 0.103 or later.
#
# KITTY_SHELL_INTEGRATION turns each group off with no-prompt-mark, no-cwd,
# no-title and no-cursor. native-prompt=<style> has the prompt drawn by the
# terminal: see "The native prompt" below.
#
# TERN_PATH_PREPEND names directories (a PATH-style list) the terminal wants
# first on PATH: they go first now, once the user's files, which may change
# it, have run. It never reaches the programs nu starts.

do --env {
	let flags = ($env.KITTY_SHELL_INTEGRATION? | default "" | split row " " | where $it != "")
	let spawn_columns = ($env.TERN_PROMPT_COLUMNS? | default "")
	let env_keys = (
		$env.TERN_PROMPT_ENV? | default "" | split row ":" | where $it =~ '^[A-Za-z_][A-Za-z0-9_]*$'
	)
	let control_file = ($env.TERN_PROMPT_FILE? | default "")
	let path_first = ($env.TERN_PATH_PREPEND? | default "" | split row (char esep) | where $it != "" | uniq)
	let resume_file = ($env.TERN_RESUME_FILE? | default "")
	# For this shell only: never for the programs it starts.
	hide-env -i KITTY_SHELL_INTEGRATION TERN_PROMPT_COLUMNS TERN_PROMPT_ENV TERN_PROMPT_FILE TERN_PATH_PREPEND TERN_RESUME_FILE
	if ($flags | is-empty) or ("disabled" in $flags) or not $nu.is-interactive {
		return
	}

	# The directories TERN_PATH_PREPEND named, first on PATH in their order
	# and each once.
	if ($path_first | is-not-empty) {
		let path = if ($env.PATH | describe) == "string" {
			$env.PATH | split row (char esep)
		} else {
			$env.PATH
		}
		$env.PATH = ($path_first | append ($path | where $it not-in $path_first))
	}

	let marks = "no-prompt-mark" not-in $flags
	let cwd = "no-cwd" not-in $flags
	let title = "no-title" not-in $flags
	let cursor = "no-cursor" not-in $flags
	# `native-prompt=<style>`: the style the pane started with.
	let spawn_style = (
		$flags | where $it starts-with "native-prompt=" | each { str substring 14.. } | get 0?
	)
	let windows = $nu.os-info.name == "windows"
	let host = (try { sys host | get hostname } catch { "" } | default "")
	# The effective uid, which stays for the session.
	let uid = if $windows {
		null
	} else {
		try { ^id -u | str trim | into int } catch { null }
	}

	# Whether nu resets the cursor keys after a command line, for a program
	# that left them in application mode.
	let reset_keys = $marks and ($env.config.shell_integration?.reset_application_mode? | default false)

	try {
		if $marks {
			$env.config.shell_integration.osc133 = false
			$env.config.shell_integration.reset_application_mode = false
		}
		if $cwd {
			$env.config.shell_integration.osc7 = false
			$env.config.shell_integration.osc9_9 = false
		}
		if $title { $env.config.shell_integration.osc2 = false }
	}

	# The marks in the prompt end in ST, which nu's line editor knows takes
	# no room on the row.
	let prompt_start = if $marks { "\e]133;A\e\\" } else { "" }
	let prompt_end = if $marks { "\e]133;B\e\\" } else { "" }

	# What nu draws when a prompt variable is unset.
	let defaults = {
		PROMPT_COMMAND: {|| $env.PWD }
		PROMPT_COMMAND_RIGHT: ""
		PROMPT_INDICATOR: "> "
		PROMPT_INDICATOR_VI_INSERT: ": "
		PROMPT_INDICATOR_VI_NORMAL: "> "
		PROMPT_MULTILINE_INDICATOR: "::: "
	}

	# The user's prompt variable `name` (or its transient twin), drawn.
	let user = {|name|
		let users = $env.__tern.user
		let value = if $name in $users { $users | get $name } else { null }
		let value = if $value != null { $value } else if $name in $defaults { $defaults | get $name } else { "" }
		match ($value | describe | str replace -r '<.*' '') {
			"closure" => { do $value | default "" | into string }
			"nothing" => ""
			_ => ($value | into string)
		}
	}

	# The integration's prompt variables, each drawing the user's within the
	# marks, or the native prompt: the blank columns Tern draws over, in the
	# marks, and nothing else.
	let left = {|name|
		let columns = $env.__tern.columns
		if $columns != null {
			$prompt_start + ("" | fill -w $columns)
		} else {
			$prompt_start + (do $user $name)
		}
	}
	let right = {|name|
		if $env.__tern.columns != null { "" } else { do $user $name }
	}
	let indicator = {|name|
		if $env.__tern.columns != null { $prompt_end } else { (do $user $name) + $prompt_end }
	}
	let multiline = {|name|
		if $env.__tern.columns != null { "" } else { do $user $name }
	}
	let ours = {
		PROMPT_COMMAND: {|| do $left PROMPT_COMMAND }
		PROMPT_COMMAND_RIGHT: {|| do $right PROMPT_COMMAND_RIGHT }
		PROMPT_INDICATOR: {|| do $indicator PROMPT_INDICATOR }
		PROMPT_INDICATOR_VI_INSERT: {|| do $indicator PROMPT_INDICATOR_VI_INSERT }
		PROMPT_INDICATOR_VI_NORMAL: {|| do $indicator PROMPT_INDICATOR_VI_NORMAL }
		PROMPT_MULTILINE_INDICATOR: {|| do $multiline PROMPT_MULTILINE_INDICATOR }
		TRANSIENT_PROMPT_COMMAND: {|| do $left TRANSIENT_PROMPT_COMMAND }
		TRANSIENT_PROMPT_COMMAND_RIGHT: {|| do $right TRANSIENT_PROMPT_COMMAND_RIGHT }
		TRANSIENT_PROMPT_INDICATOR: {|| do $indicator TRANSIENT_PROMPT_INDICATOR }
		TRANSIENT_PROMPT_INDICATOR_VI_INSERT: {|| do $indicator TRANSIENT_PROMPT_INDICATOR_VI_INSERT }
		TRANSIENT_PROMPT_INDICATOR_VI_NORMAL: {|| do $indicator TRANSIENT_PROMPT_INDICATOR_VI_NORMAL }
		TRANSIENT_PROMPT_MULTILINE_INDICATOR: {|| do $multiline TRANSIENT_PROMPT_MULTILINE_INDICATOR }
	}

	$env.__tern = {
		# The user's prompt variables, by name.
		user: {}
		# The native prompt's blank columns for this prompt; null: the user's.
		columns: null
		# Whether a command line ran since the last prompt.
		ran: false
		# What the pager hints replaced: name, whether it was set, its value.
		hinted: []
		# One-time file holding OSC 7577 resume argv lines.
		resume_file: $resume_file
		# The last command line run, which a question may be about.
		last: ""
		# What `?` at an empty prompt runs (below), when Tern's executable is
		# known.
		ask: null
	}

	# Takes the prompt variables: one that isn't the integration's was set
	# since (at the start, by the user's files) and becomes the user's. A
	# transient prompt is taken only when the user has one: nu draws the
	# usual prompt in its place otherwise.
	let claim = {||
		for name in ($ours | columns) {
			let current = if $name in $env { $env | get $name } else { null }
			let own = ($ours | get $name)
			if $current == $own { continue }
			if ($name starts-with "TRANSIENT_") and $current == null {
				if $name in $env.__tern.user {
					$env.__tern.user = ($env.__tern.user | reject $name)
				}
				continue
			}
			# `merge`, as `upsert` would call a closure for the value.
			$env.__tern.user = ($env.__tern.user | merge {$name: $current})
			load-env {$name: $own}
		}
	}
	# Without marks or a native prompt the user's prompt stays as it is.
	let prompts = $marks or $spawn_style != null
	if $prompts {
		do --env $claim
	}

	# Writes to the terminal.
	let emit = {|text| print -n $text }

	let report_cwd = {||
		if not $cwd { return }
		mut path = $env.PWD
		if $windows {
			# C:\dir becomes /C:/dir and \\server\share //server/share.
			$path = ($path | str replace -a '\' '/')
			if not ($path starts-with "/") { $path = "/" + $path }
		}
		# Percent-encoded, but for what a URL path keeps as it is.
		let url = ($path | url encode | str replace -a "%2D" "-" | str replace -a "%5F" "_" | str replace -a "%7E" "~")
		do $emit $"\e]7;file://($host)($url)\a"
	}

	let set_title = {|text|
		if $title {
			do $emit $"\e]2;($text | str replace -ar '[\x00-\x1f\x7f]' '')\a"
		}
	}

	# With `TERN_LENSES=1`, the variables that keep command line `line` from
	# paging or redrawing its progress, as name/value records with the lens
	# that reads the output, so Tern can show it natively. Lines with pipes,
	# lists or redirections get none, nor do commands whose lens is off
	# (`TERN_LENSES_OFF`).
	let hints = {|line, words|
		if ($env.TERN_LENSES? | default "") != "1" or ($line =~ '[|;&<>]') {
			return []
		}
		mut w = if $words == null { $line | split row " " | where $it != "" } else { $words }
		let wrappers = [sudo env time command nice nohup]
		while ($w | is-not-empty) and (($w.0 in $wrappers) or ($w.0 =~ '^[A-Za-z_][A-Za-z0-9_]*=')) {
			let first = $w.0
			$w = ($w | skip 1)
			if $first in $wrappers {
				while ($w | is-not-empty) and ($w.0 starts-with "-") { $w = ($w | skip 1) }
			}
		}
		if ($w | is-empty) { return [] }
		let prog = ($w.0 | split row "/" | last)
		$w = ($w | skip 1)
		let found = match $prog {
			"git" => {
				while ($w | is-not-empty) and ($w.0 starts-with "-") {
					# `git -p log` asks for the pager: leave it be.
					if $w.0 in [-p --paginate] { return [] }
					if $w.0 in [-C -c] { $w = ($w | skip 1) }
					$w = ($w | skip 1)
				}
				let verb = ($w | get 0? | default "")
				if $verb == "diff" {
					# An external diff tool (`GIT_EXTERNAL_DIFF` or
					# `diff.external`, as difftastic is set up) prints what no
					# lens reads: git's pager stays.
					if "--no-ext-diff" not-in $w {
						if ($env.GIT_EXTERNAL_DIFF? | default "" | is-not-empty) { return [] }
						let external = (try { ^git config --get diff.external | complete | get stdout } catch { "" })
						if ($external | str trim | is-not-empty) { return [] }
					}
					[{lens: git.diff, name: GIT_PAGER, value: cat}]
				} else if $verb in [log show branch tag stash reflog blame shortlog] {
					[{lens: $"git.($verb)", name: GIT_PAGER, value: cat}]
				} else if $verb == "grep" {
					[{lens: search.grep, name: GIT_PAGER, value: cat}]
				} else if $verb in [ls-files ls-tree] {
					[{lens: git.files, name: GIT_PAGER, value: cat}]
				} else {
					[]
				}
			}
			"jj" => {
				let valued = [-R --repository --at-op --at-operation --config --config-file --color]
				while ($w | is-not-empty) and ($w.0 starts-with "-") {
					if $w.0 == "--" {
						$w = ($w | skip 1)
						break
					}
					if ($w.0 in $valued) { $w = ($w | skip 1) }
					$w = ($w | skip 1)
				}
				let verb = ($w | get 0? | default "")
				if $verb in [st status] {
					[{lens: jj.status, name: JJ_PAGER, value: cat}]
				} else if $verb in [log diff] {
					[{lens: $"jj.($verb)", name: JJ_PAGER, value: cat}]
				} else {
					[]
				}
			}
			"docker" => {
				let first = ($w | get 0? | default "")
				let second = ($w | get 1? | default "")
				if $first == "build" or ($first in [compose buildx] and $second == "build") {
					[{lens: docker.build, name: BUILDKIT_PROGRESS, value: plain}]
				} else {
					[]
				}
			}
			"gh" => {
				let lens = match ($w | first 2 | str join " ") {
					"pr list" | "issue list" | "run list" | "repo list" | "release list" => "gh.list"
					"pr view" | "issue view" | "run view" | "pr checks" => "gh.view"
					_ => ""
				}
				[{lens: $lens, name: GH_PAGER, value: cat}]
			}
			"man" => [{lens: docs.man, name: MANPAGER, value: cat}]
			"systemctl" | "journalctl" => [{lens: docs.systemd, name: SYSTEMD_PAGER, value: cat}]
			"aws" => [{lens: cloud.json, name: AWS_PAGER, value: ""}]
			"bat" => [{lens: view.file, name: BAT_PAGING, value: never}]
			"psql" => [{lens: view.sql, name: PSQL_PAGER, value: cat}]
			"ls" => [{lens: files.ls, name: CLICOLOR, value: "1"}]
			_ => []
		}
		let off = ($env.TERN_LENSES_OFF? | default "" | split row " " | where $it != "")
		$found | where $it.lens not-in $off
	}

	# Puts back what the pager hints replaced.
	let unhint = {||
		for hint in ($env.__tern.hinted | reverse) {
			if $hint.set {
				load-env {$hint.name: $hint.value}
			} else {
				hide-env -i $hint.name
			}
		}
		$env.__tern.hinted = []
	}

	# The native prompt.
	#
	# The style can change while nu runs (a pick in Tern's settings, or a
	# preview while one is hovered): TERN_PROMPT_FILE holds one line
	# `<style>\t<columns>`, read at every prompt; without it the spawn's
	# style and columns stay. A preset style has the native prompt; the
	# `imported` style (the user's own powerlevel10k configuration, which
	# only zsh draws) has the user's own prompt, marked as the plain
	# integration marks it.
	#
	# Before each prompt is drawn, nu writes the shell state (stencil-term's
	# `ShellState`) to the terminal:
	#
	#   ESC _ npp;s;<json> ESC \
	#
	#   {"status":1,"duration_ms":2300,"jobs":1,"uid":501,
	#    "env":{"HOME":"/Users/can","PATH":"…"}}
	#
	# `duration_ms` only when a command line ran since the previous prompt,
	# `env` the TERN_PROMPT_ENV variables that are set (a list joined as nu
	# passes it on: by the path separator). The prompt nu draws is the start
	# mark, the columns blank, the end mark: no right prompt, no indicator,
	# no continuation indicator. The state is not part of the prompt, so a
	# redraw doesn't resend it.
	let native_style = {||
		mut spec = [$spawn_style $spawn_columns]
		if ($control_file | is-not-empty) {
			let line = (try { open --raw $control_file | lines | get 0? } catch { null })
			if $line != null {
				let fields = ($line | split row "\t")
				if ($fields | length) >= 2 and ($fields.0 | is-not-empty) and ($fields.1 | is-not-empty) {
					$spec = ($fields | first 2)
				}
			}
		}
		if $spec.0 == "imported" or not ($spec.1 =~ '^[0-9]+$') {
			null
		} else {
			$spec.1 | into int
		}
	}

	let state = {|ran|
		mut state = {status: ($env.LAST_EXIT_CODE? | default 0)}
		if $ran {
			let duration = ($env.CMD_DURATION_MS? | default "")
			if ($duration | into string) =~ '^[0-9]+$' {
				$state.duration_ms = ($duration | into int)
			}
		}
		$state.jobs = (try { job list | length } catch { 0 })
		if $uid != null { $state.uid = $uid }
		mut vars = {}
		for key in ($env_keys | where $it in $env) {
			let value = ($env | get $key)
			let text = match ($value | describe | str replace -r '<.*' '') {
				"list" => (try { $value | each { into string } | str join (char esep) } catch { null })
				"string" => $value
				_ => (try { $value | into string } catch { null })
			}
			if $text != null { $vars = ($vars | insert $key $text) }
		}
		$state.env = $vars
		$state | to json -r
	}

	# First of the prompt hooks: the command that ran is done, before
	# anything the user's hooks print.
	let finished = {||
		do --env $unhint
		if $env.__tern.ran and $marks {
			do $emit $"\e]133;D;($env.LAST_EXIT_CODE? | default 0)\a"
		}
		if $reset_keys { do $emit "\e[?1l" }
	}

	# Last of the prompt hooks: what the user's hooks changed is in.
	let prompt = {||
		let rf = ($env.__tern.resume_file? | default "")
		if ($rf | is-not-empty) {
			$env.__tern.resume_file = ""
			if ($rf | path exists) {
				let raw = (try { open --raw $rf | decode utf-8 } catch { "" })
				try { rm -f $rf }
				if ($raw | is-not-empty) {
					let trimmed = if ($raw | str ends-with "\n") { $raw | str substring 0..-2 } else { $raw }
					let args = ($trimmed | split row "\n")
					if ($args | is-not-empty) {
						let prog = ($args | first)
						let rest = ($args | skip 1)
						let line = ($args | each { to text } | str join " ")
						if $marks {
							do $emit $"\e]133;C;cmdline_url=($line | url encode --all)\a"
						}
						# Keep the restored title until the resumed program sets its own.
						if $cursor { do $emit "\e[2 q" }
						try { ^($prog) ...($rest) }
						let code = ($env.LAST_EXIT_CODE? | default 0)
						if $marks {
							do $emit $"\e]133;D;($code)\a"
						}
					}
				}
			}
		}
		let ran = $env.__tern.ran
		$env.__tern.ran = false
		if $prompts {
			do --env $claim
		}
		$env.__tern.columns = if $spawn_style != null { do $native_style } else { null }
		if $spawn_style != null {
			do $emit $"\e_npp;s;(do $state $ran)\e\\"
		}
		do $report_cwd
		do $set_title $env.PWD
		if $cursor { do $emit "\e[5 q" }
	}

	# The command a `?` runs at an empty prompt (below). nu runs the hooks
	# around it as around a command line: it is not one.
	let ask_command = "do $env.__tern.ask"

	# The line and literal words of a command forced external by `^`. The
	# flattened AST exposes input-relative byte spans and, for `NAME=value
	# ^cmd`, the tokens inside the implicit `with-env` closure.
	let external = {|line|
		if not ($line | str contains "^") or $line !~ '^\s*(\^|[A-Za-z_][A-Za-z0-9_]*=)' or ($line =~ '[[:cntrl:]]') {
			return null
		}
		let parts = (try { ast --flatten $line } catch { [] })
		let command = ($parts | skip while {|part| $part.shape in [shape_string shape_record] })
		let words = if ($command | get 0?.shape?) == "shape_closure" and ($command | get 0?.content?) == "^" {
			$command | skip 1
		} else if ($line | str trim --left | str starts-with "^") {
			$command
		} else {
			return null
		}
		let head = ($words | get 0?)
		if $head.shape? != "shape_external" { return null }

		let at = $head.span.start - 1
		let bytes = ($line | encode utf-8)
		if $at < 0 or ($bytes | bytes at $at..$at) != 0x[5e] { return null }
		let run = (($bytes | bytes at ..<$at | decode utf-8) + ($bytes | bytes at ($at + 1).. | decode utf-8))
		let argv = if ($words | skip 1 | all {|part| $part.shape == "shape_externalarg" }) {
			$words | each {|part|
				let word = $part.content
				if ($word | str starts-with "'") or ($word | str starts-with '"') {
					try { $word | from nuon } catch { $word }
				} else {
					$word
				}
			}
		} else {
			[]
		}
		{line: $run, words: $argv}
	}

	# `text` as one shell word, for `cmdline=`.
	let quoted = {|text| "'" + ($text | str replace -a "'" "'\\''") + "'" }

	# Last of the hooks before a command line runs, right before its output.
	let execute = {||
		let line = (commandline)
		if ($line | str trim | is-empty) or $line == $ask_command { return }
		# A key binding's block (`executehostcommand`) that opens with a
		# comment line marks itself as no command of the user's: atuin's
		# Ctrl+R puts its `# <uuid>` token there, which history skips too.
		if ($line =~ '^#[^\n]*\n') { return }
		$env.__tern.ran = true
		$env.__tern.last = $line
		let external = (do $external $line)
		if $marks {
			let lines = if $external != null {
				$"cmdline=(do $quoted $line);cmdline_expanded=(do $quoted $external.line)"
			} else {
				$"cmdline_url=($line | url encode --all)"
			}
			do $emit $"\e]133;C;($lines)\a"
		}
		mut hinted = []
		for hint in (do $hints $line $external.words?) {
			let set = $hint.name in $env
			let value = if $set { $env | get $hint.name } else { null }
			$hinted = ($hinted | append {name: $hint.name, set: $set, value: $value})
			load-env {$hint.name: $hint.value}
		}
		$env.__tern.hinted = $hinted
		do $set_title $line
		if $cursor { do $emit "\e[2 q" }
	}

	$env.config.hooks.pre_prompt = (
		$env.config.hooks.pre_prompt? | default [] | prepend $finished | append $prompt
	)
	$env.config.hooks.pre_execution = ($env.config.hooks.pre_execution? | default [] | append $execute)

	# `tern`'s command line, completed by the Tern that started this shell:
	# `$TERN_EXE __complete WORD…` (protocol: app/tern/src/completion.rs).
	# Any other command line completes as before: through the user's
	# external completer when there is one, as nu's file names otherwise
	# (`null`). So do a `tern` word that takes a file or a directory and has
	# no other candidates, and the words that start a command line of their
	# own (`tern ssh …`).
	#
	# nu 0.116 hands a completer the inputs its parameters name (`token`,
	# `place`, `buffer`; `place.command` is the old positional word list),
	# and the user's is called with those it names; an older nu hands it the
	# words.
	let tern_exe = ($env.TERN_EXE? | default "")
	if ($tern_exe | is-not-empty) {
		let previous = ($env.config.completions?.external?.completer?)
		let named = (
			scope commands | where name == "commandline complete"
			| get 0?.signatures? | default {} | values | flatten
			| any {|p| $p.parameter_name? == "input" }
		)
		let wants = if $previous == null {
			[]
		} else {
			view source $previous | parse -r '^\{\s*\|(?<p>[^|]*)\|' | get 0?.p? | default ""
			| str replace -ar ':\s*[^,\s]+' '' | split row -r '[,\s]+' | where $it != ""
		}
		let others = {|inputs|
			if $previous == null { return null }
			if not $named { return (do $previous $inputs.place.command) }
			let args = ($wants | each {|name|
				match $name {
					"token" => $inputs.token
					"place" => $inputs.place
					"buffer" => $inputs.buffer
					_ => $inputs.place.command
				}
			})
			do $previous ...$args
		}
		let complete = {|inputs|
			let spans = $inputs.place.command
			if ($spans | is-empty) or ($spans.0 | path basename) != "tern" {
				return (do $others $inputs)
			}
			let words = ($spans | skip 1)
			let current = ($words | last)
			let records = (try { ^$tern_exe __complete ...$words | complete | get stdout | lines } catch { [] })
			mut found = []
			for rec in $records {
				if ($rec starts-with ":line ") {
					# Word N of those given starts a command line of its own.
					let at = ($rec | str substring 6.. | into int) + 1
					return (do $others ($inputs | upsert place.command ($spans | skip $at)))
				}
				let parts = ($rec | split row "\t")
				if ($parts | length) == 3 and ($parts.1 starts-with $current) {
					$found = ($found | append {value: $parts.1, description: $parts.2})
				}
			}
			if ($found | is-empty) { null } else { $found }
		}
		$env.config.completions.external.completer = if $named {
			{|token, place, buffer| do $complete {token: $token, place: $place, buffer: $buffer} }
		} else {
			{|spans| do $complete {token: null, place: {command: $spans}, buffer: null} }
		}

		# `?` at an empty prompt asks omp (`tern ask`, see app/tern/src/ask.rs),
		# which asks for the question in the pane; anywhere else it is typed. The
		# exchange is output under the prompt, between the marks of a command's
		# start and end, and a command the user takes from the answer becomes
		# the line of the prompt nu draws after it. omp hears the last command
		# and the status it left. nu checks Enter's line for unclosed quotes
		# before any hook sees it, so a `?` typed ahead of a question (`? what's
		# this`) could not reach one.
		$env.__tern.ask = {||
			if not ((commandline) | str trim | is-empty) {
				commandline edit --insert "?"
				return
			}
			let status = ($env.LAST_EXIT_CODE? | default 0)
			let out = (mktemp -t tern-ask.XXXXXX)
			mut args = [ask --shell nushell --status $status --out $out]
			if ($env.__tern.last | is-not-empty) { $args = ($args | append [--last $env.__tern.last]) }
			if $marks { do $emit "\e]133;C;cmdline_url=%3F\a" }
			try { ^$tern_exe ...$args -- "" } catch { }
			let code = ($env.LAST_EXIT_CODE? | default 0)
			if $marks { do $emit $"\e]133;D;($code)\a" }
			let taken = (try { open --raw $out | decode utf-8 } catch { "" })
			rm -f $out
			commandline edit --replace $taken
		}
		let keys = ($env.config.keybindings? | default [])
		if not ($keys | any {|key| ($key.keycode? | default "") == "char_?" }) {
			# Shifted where the keyboard protocol reports Shift. Each binding is
			# named apart: nu 0.116 warns at startup about names bindings share.
			$env.config.keybindings = ($keys | append ([none shift] | each {|modifier|
				{
					name: $"tern_ask_($modifier)"
					modifier: $modifier
					keycode: "char_?"
					mode: [emacs vi_insert]
					event: {send: executehostcommand, cmd: $ask_command}
				}
			}))
		}
	}
}
