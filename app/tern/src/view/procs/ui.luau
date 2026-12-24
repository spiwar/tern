-- The task-manager block: sorting, filtering, tree-building/folding,
-- selection, column/meter/detail/page formatting, and command routing in
-- Luau over the thin `procs` capability (`ui.cap`). `ui.vlist` pages only
-- the visible rows from `Table`; all presentation and logic live here.

local kit = tern.kit

local LOOK = table.freeze({ icon = "bi", caption = "bl", inline = false, seg = "", tab = "kit-tab", chipX = "chip-x" })
local CHIP = table.freeze({ icon = "bi", caption = "pr-chl" })
local PILL = table.freeze({ icon = "", caption = "bp-l" })
local SWIPED = table.freeze({ icon = "", caption = "" })
local DETAIL = table.freeze({ row = "pr-ft", name = "pr-fn", facts = "pr-ff", detail = "pr-fcmd" })
local FACTS = table.freeze({ row = "ps-row pr-fact", label = "ps-lbl", value = "ps-val pr-fv" })
local METERS = table.freeze({ "cpu", "memory", "gpu" })
local COLUMNS = table.freeze({ "pid", "user", "cpu", "memory", "gpu", "threads", "disk" })
local CELL = table.freeze({
	pid = "pr-c pid",
	user = "pr-c user",
	cpu = "pr-c cpu",
	memory = "pr-c memory",
	gpu = "pr-c gpu",
	threads = "pr-c threads",
	disk = "pr-c disk",
})
local UNITS = table.freeze({ "B", "KB", "MB", "GB", "TB" })
local INTERVALS = table.freeze({ 500, 1000, 2000, 5000 })
local BAR = table.freeze({ cpu = 1, memory = 2 })
local METER_TRACE = 26
local PAGE_TRACE = 64
local HISTORY = 60
local PAGE_ROWS = 16
local ROW_HEIGHT = 25
local PHONE_ROW_HEIGHT = 56
local PROJECTED_ROWS = 500
local STEPS = table.freeze({ "up", "down", "home", "end", "pageup", "pagedown" })
local FILTER_KEYS = table.freeze({ down = "table", enter = "table", escape = "clear" })
local DEFAULT_QUIT_KEYS = table.freeze({ "⌫" })
local DEFAULT_FORCE_KEYS = table.freeze({ "⌘", "⌫" })
local SWIPE = table.freeze({ left = "quit", reveal = table.freeze({ left = 160 }), commit = 0.6 })
local CLOSE = table.freeze({ left = "quit", reveal = table.freeze({ left = 160 }), commit = 0.6, open = false })

local v = kit.view()
local labels: { [string]: any } = {}
local quitKeys: { string } = DEFAULT_QUIT_KEYS
local forceKeys: { string } = DEFAULT_FORCE_KEYS
local columns: { any } = {}
local colByCode: { [string]: any } = {}
local handle: any = nil
local snap: any = nil
local frame: any = {}
local typed = ""
local swiped: string? = nil
local keymaps: { [number]: any } = {}
local modes: any = nil
local rowActions: any = nil
local rowOn: any = nil
local lastMirrorJson = ""
local lastSyncedRows = ""

-- View state owned in Luau.
local st = {
	selected = {} :: { [number]: number }, -- pid -> born
	cursor = nil :: number?,
	anchor = nil :: number?,
	shut = {} :: { [number]: boolean },
	query = "",
	typing = false,
	page = nil :: { pid: number, name: string, cpu: { number }, seq: number, gone: boolean }?,
	lastSeq = nil :: number?,
	lastPops = 0,
	lastFilterSeq = 0,
}

-- Computed arrangement for current snapshot + settings.
local arranged: { any } = {}
local rowOfPid: { [number]: number } = {}
local procByPid: { [number]: any } = {}

-- ------------------------------------------------------------------- json

local JSON_ESC = table.freeze({
	['"'] = '\\"',
	["\\"] = "\\\\",
	["\b"] = "\\b",
	["\f"] = "\\f",
	["\n"] = "\\n",
	["\r"] = "\\r",
	["\t"] = "\\t",
})

local function jsonStr(s: string): string
	return '"' .. string.gsub(s, '[%z\1-\31\\"]', function(ch)
		return JSON_ESC[ch] or string.format("\\u%04x", string.byte(ch))
	end) .. '"'
end

local function isArray(t: { [any]: any }): boolean
	local n = 0
	for k in pairs(t) do
		if type(k) ~= "number" or k < 1 or k % 1 ~= 0 then
			return false
		end
		n += 1
	end
	return n == #t
end

local function jsonEncode(val: any): string
	local ty = type(val)
	if val == nil then
		return "null"
	elseif ty == "boolean" or ty == "number" then
		return tostring(val)
	elseif ty == "string" then
		return jsonStr(val)
	elseif ty == "table" then
		local out = {}
		if isArray(val) then
			for i = 1, #val do
				out[i] = jsonEncode(val[i])
			end
			return "[" .. table.concat(out, ",") .. "]"
		end
		for k, valItem in pairs(val) do
			if valItem ~= nil then
				table.insert(out, jsonStr(tostring(k)) .. ":" .. jsonEncode(valItem))
			end
		end
		return "{" .. table.concat(out, ",") .. "}"
	end
	return "null"
end

local function jsonDecode(src: string): any
	local pos = 1
	local len = #src
	local parseVal

	local function skipWs()
		local _, nxt = string.find(src, "^[ \t\r\n]+", pos)
		if nxt then
			pos = nxt + 1
		end
	end

	local function parseString(): string
		pos += 1
		local chunks = {}
		while pos <= len do
			local ch = string.sub(src, pos, pos)
			if ch == '"' then
				pos += 1
				return table.concat(chunks)
			elseif ch == "\\" then
				pos += 1
				local esc = string.sub(src, pos, pos)
				pos += 1
				if esc == '"' or esc == "\\" or esc == "/" then
					table.insert(chunks, esc)
				elseif esc == "n" then
					table.insert(chunks, "\n")
				elseif esc == "r" then
					table.insert(chunks, "\r")
				elseif esc == "t" then
					table.insert(chunks, "\t")
				elseif esc == "b" then
					table.insert(chunks, "\b")
				elseif esc == "f" then
					table.insert(chunks, "\f")
				elseif esc == "u" then
					local hex = string.sub(src, pos, pos + 3)
					pos += 4
					local code = tonumber(hex, 16)
					if code then
						table.insert(chunks, utf8.char(code))
					end
				end
			else
				local nxt = string.find(src, '[\\"]', pos)
				if not nxt then
					table.insert(chunks, string.sub(src, pos))
					pos = len + 1
					break
				end
				if nxt > pos then
					table.insert(chunks, string.sub(src, pos, nxt - 1))
				end
				pos = nxt
			end
		end
		return table.concat(chunks)
	end

	local function parseObj()
		pos += 1
		local obj = {}
		skipWs()
		if string.sub(src, pos, pos) == "}" then
			pos += 1
			return obj
		end
		while pos <= len do
			skipWs()
			local k = parseString()
			skipWs()
			if string.sub(src, pos, pos) == ":" then
				pos += 1
			end
			obj[k] = parseVal()
			skipWs()
			local ch = string.sub(src, pos, pos)
			if ch == "," then
				pos += 1
			elseif ch == "}" then
				pos += 1
				break
			else
				break
			end
		end
		return obj
	end

	local function parseArr()
		pos += 1
		local arr = {}
		skipWs()
		if string.sub(src, pos, pos) == "]" then
			pos += 1
			return arr
		end
		while pos <= len do
			table.insert(arr, parseVal())
			skipWs()
			local ch = string.sub(src, pos, pos)
			if ch == "," then
				pos += 1
			elseif ch == "]" then
				pos += 1
				break
			else
				break
			end
		end
		return arr
	end

	parseVal = function()
		skipWs()
		local ch = string.sub(src, pos, pos)
		if ch == "{" then
			return parseObj()
		elseif ch == "[" then
			return parseArr()
		elseif ch == '"' then
			return parseString()
		elseif ch == "t" then
			pos += 4
			return true
		elseif ch == "f" then
			pos += 5
			return false
		elseif ch == "n" then
			pos += 4
			return nil
		else
			local s, e = string.find(src, "^%-?%d+%.?%d*[eE]?[%+%-]?%d*", pos)
			if s and e then
				pos = e + 1
				return tonumber(string.sub(src, s, e))
			end
		end
		return nil
	end

	local ok, res = pcall(parseVal)
	return if ok then res else nil
end

-- ------------------------------------------------------------------- units & formatting

-- `text` in place of `slot`, as written: `%` is special in a `gsub`
-- replacement string, and translated labels, process names and filters hold it.
local function fill(tmpl: string, slot: string, text: string): string
	return (string.gsub(tmpl, slot, function()
		return text
	end))
end

local function formatSize(bytes: number): string
	local value = math.max(0, bytes)
	local unit = 1
	while value >= 1024 and unit < #UNITS do
		value /= 1024
		unit += 1
	end
	if unit == 1 then
		local tmpl = labels.unitB or "__VAL__ B"
		return (string.gsub(tmpl, "__VAL__", tostring(math.floor(value))))
	elseif value < 10 then
		return string.format("%.1f %s", value, UNITS[unit])
	end
	return string.format("%.0f %s", value, UNITS[unit])
end

local function formatRate(bytes: number): string
	if bytes <= 0 then
		return ""
	end
	local tmpl = labels.unitRate or "__VAL__/s"
	return (string.gsub(tmpl, "__VAL__", formatSize(bytes)))
end

local function formatShare(pct: number): string
	return string.format("%.1f", math.max(0, pct))
end

local function formatPct(share: number): number
	return math.floor(math.clamp(share, 0, 1) * 100 + 0.5)
end

local function stateClass(state: string): string
	if state == "running" then
		return "run"
	elseif state == "stopped" then
		return "stop"
	elseif state == "zombie" then
		return "zombie"
	end
	return "rest"
end

local function stateLabel(state: string): string
	if state == "running" then
		return labels.stateRunning or "running"
	elseif state == "sleeping" then
		return labels.stateSleeping or "sleeping"
	elseif state == "idle" then
		return labels.stateIdle or "idle"
	elseif state == "stopped" then
		return labels.stateStopped or "stopped"
	elseif state == "zombie" then
		return labels.stateZombie or "zombie"
	end
	return labels.stateOther or "other"
end

local function formatAge(sec: number, compact: boolean): string
	local s = math.max(0, math.floor(sec))
	if s < 60 then
		return if compact then "now" else "just now"
	elseif s < 3600 then
		local m = math.floor(s / 60)
		return if compact then tostring(m) .. "m" elseif m == 1 then "1 minute ago" else tostring(m) .. " minutes ago"
	elseif s < 86400 then
		local h = math.floor(s / 3600)
		return if compact then tostring(h) .. "h" elseif h == 1 then "1 hour ago" else tostring(h) .. " hours ago"
	elseif s < 604800 then
		local d = math.floor(s / 86400)
		return if compact then tostring(d) .. "d" elseif d == 1 then "yesterday" else tostring(d) .. " days ago"
	elseif s < 2592000 then
		local w = math.floor(s / 604800)
		return if compact then tostring(w) .. "w" elseif w == 1 then "1 week ago" else tostring(w) .. " weeks ago"
	elseif s < 31536000 then
		local mo = math.floor(s / 2592000)
		return if compact then tostring(mo) .. "mo" elseif mo == 1 then "1 month ago" else tostring(mo) .. " months ago"
	end
	local y = math.floor(s / 31536000)
	return if compact then tostring(y) .. "y" elseif y == 1 then "1 year ago" else tostring(y) .. " years ago"
end

local function formatArgs(cmd: { string }?): string
	if not cmd then
		return ""
	end
	local out = {}
	local totalLen = 0
	for i = 2, math.min(9, #cmd) do
		local arg = cmd[i]
		local short = arg
		if string.sub(arg, 1, 1) == "/" then
			short = string.match(arg, "([^/]+)$") or arg
		end
		if #out > 0 then
			totalLen += 1
		end
		totalLen += #short
		table.insert(out, short)
		if totalLen > 120 then
			break
		end
	end
	return table.concat(out, " ")
end

local function commandLine(p: any): string
	if p.cmd and #p.cmd > 0 then
		return table.concat(p.cmd, " ")
	end
	return p.exe or ""
end

local function formatEvery(ms: number): string
	if ms % 1000 == 0 then
		return (string.gsub(labels.everySec or "__VAL__ s", "__VAL__", tostring(math.floor(ms / 1000))))
	end
	return (string.gsub(labels.everyFrac or "__VAL__ s", "__VAL__", tostring(ms / 1000)))
end

local function formatHelpers(n: number): string
	if n == 1 then
		return labels.oneHelper or "1 helper"
	end
	return (string.gsub(labels.nHelpers or "__N__ helpers", "__N__", tostring(n)))
end

local function formatSpan(ms: number): string
	local secs = math.floor(HISTORY * ms / 1000)
	if secs == 60 then
		return labels.spanOneMin or "CPU · last minute"
	elseif secs >= 60 and secs % 60 == 0 then
		return (string.gsub(labels.spanMin or "__N__ min", "__N__", tostring(math.floor(secs / 60))))
	end
	return (string.gsub(labels.spanSec or "__N__ s", "__N__", tostring(secs)))
end

local function processFacts(p: any): string
	local out = { string.gsub(labels.factPid or "PID __VAL__", "__VAL__", tostring(p.pid)) }
	if p.parent then
		local par = procByPid[p.parent]
		local pName = if par then " (" .. par.name .. ")" else ""
		local s = string.gsub(labels.factParent or "parent __P____N__", "__P__", tostring(p.parent))
		s = fill(s, "__N__", pName)
		table.insert(out, s)
	end
	if p.user then
		table.insert(out, p.user)
	end
	table.insert(out, stateLabel(p.state))
	if p.started and p.started > 0 and snap and snap.now then
		local ago = formatAge(snap.now - p.started, false)
		table.insert(out, (string.gsub(labels.factStarted or "started __AGO__", "__AGO__", ago)))
	end
	if p.threads then
		table.insert(out, (string.gsub(labels.factThreads or "__N__ threads", "__N__", tostring(p.threads))))
	end
	if p.gpuMemory and p.gpuMemory > 0 then
		table.insert(out, (string.gsub(labels.factGpuMem or "GPU __VAL__", "__VAL__", formatSize(p.gpuMemory))))
	end
	local diskSum = (p.diskRead or 0) + (p.diskWrite or 0)
	if diskSum > 0 then
		local s = string.gsub(labels.factDisk or "disk __R__ / __W__", "__R__", formatSize(p.diskRead or 0))
		s = string.gsub(s, "__W__", formatSize(p.diskWrite or 0))
		table.insert(out, s)
	end
	return table.concat(out, " · ")
end

-- ------------------------------------------------------------------- arrange (sort, filter, tree)

local function procMatches(p: any, q: string): boolean
	if q == "" then
		return true
	end
	if string.match(q, "^%d+$") then
		local pidStr = tostring(p.pid)
		if string.sub(pidStr, 1, #q) == q then
			return true
		end
	end
	if string.find(string.lower(p.name), q, 1, true) then
		return true
	end
	if p.user and string.find(string.lower(p.user), q, 1, true) then
		return true
	end
	if p.cmd then
		for _, arg in p.cmd do
			if string.find(string.lower(arg), q, 1, true) then
				return true
			end
		end
	end
	return false
end

local function makeComparator(procs: { any }, block: any)
	local sortCol = block.sort or "cpu"
	local desc = block.descending ~= false
	local names: { [number]: string } = {}
	if sortCol == "name" then
		for i, p in procs do
			names[i] = string.lower(p.name)
		end
	end
	return function(ia: number, ib: number): boolean
		local a, b = procs[ia], procs[ib]
		local cmp = 0
		if sortCol == "name" then
			if names[ia] ~= names[ib] then
				cmp = if names[ia] < names[ib] then -1 else 1
			end
		elseif sortCol == "pid" then
			if a.pid ~= b.pid then
				cmp = if a.pid < b.pid then -1 else 1
			end
		elseif sortCol == "user" then
			local ua, ub = a.user, b.user
			if ua ~= ub then
				if ua == nil then
					cmp = -1
				elseif ub == nil then
					cmp = 1
				else
					cmp = if ua < ub then -1 else 1
				end
			end
		elseif sortCol == "cpu" then
			if a.cpu ~= b.cpu then
				cmp = if a.cpu < b.cpu then -1 else 1
			end
		elseif sortCol == "memory" then
			if a.memory ~= b.memory then
				cmp = if a.memory < b.memory then -1 else 1
			end
		elseif sortCol == "gpu" then
			local ga, gb = a.gpu or -1.0, b.gpu or -1.0
			if ga ~= gb then
				cmp = if ga < gb then -1 else 1
			end
		elseif sortCol == "threads" then
			local ta, tb = a.threads, b.threads
			if ta ~= tb then
				if ta == nil then
					cmp = -1
				elseif tb == nil then
					cmp = 1
				else
					cmp = if ta < tb then -1 else 1
				end
			end
		elseif sortCol == "disk" then
			local da = (a.diskRead or 0) + (a.diskWrite or 0)
			local db = (b.diskRead or 0) + (b.diskWrite or 0)
			if da ~= db then
				cmp = if da < db then -1 else 1
			end
		end
		if cmp ~= 0 then
			if desc then
				return cmp > 0
			end
			return cmp < 0
		end
		return a.pid < b.pid
	end
end

local function computeArrangement()
	arranged = {}
	rowOfPid = {}
	procByPid = {}
	if not snap or not snap.procs or #snap.procs == 0 then
		return
	end
	local procs = snap.procs
	for _, p in procs do
		procByPid[p.pid] = p
	end
	local block = (snap.settings and snap.settings.block) or { sort = "cpu", descending = true, tree = false }
	local q = st.query
	local filtered = q ~= ""
	local orderCmp = makeComparator(procs, block)
	local matched = {}
	for i, p in procs do
		matched[i] = procMatches(p, q)
	end

	if not block.tree then
		local list = {}
		for i = 1, #procs do
			if matched[i] then
				table.insert(list, i)
			end
		end
		table.sort(list, orderCmp)
		for idx, i in list do
			local p = procs[i]
			arranged[idx] = {
				proc = p,
				pid = p.pid,
				depth = 0,
				kids = false,
				helpers = 0,
				shut = false,
				context = false,
			}
			rowOfPid[p.pid] = idx
		end
		return
	end

	local indexByPid = {}
	for i, p in procs do
		indexByPid[p.pid] = i
	end
	local function parentOf(i: number): number?
		local pp = procs[i].parent
		if pp and pp ~= procs[i].pid then
			return indexByPid[pp]
		end
		return nil
	end
	local kept = {}
	for i = 1, #procs do
		kept[i] = matched[i]
	end
	if filtered then
		for i = 1, #procs do
			if matched[i] then
				local at = parentOf(i)
				local steps = 0
				while at and not kept[at] and steps < #procs do
					kept[at] = true
					at = parentOf(at)
					steps += 1
				end
			end
		end
	end
	local kids: { [number]: { number } } = {}
	local roots = {}
	for i = 1, #procs do
		kids[i] = {}
	end
	for i = 1, #procs do
		if kept[i] then
			local p = parentOf(i)
			if p and kept[p] then
				table.insert(kids[p], i)
			else
				table.insert(roots, i)
			end
		end
	end
	table.sort(roots, orderCmp)
	for i = 1, #procs do
		if #kids[i] > 1 then
			table.sort(kids[i], orderCmp)
		end
	end

	local seen = {}
	local function walk(rootIdx: number)
		local stack = { { rootIdx, 0, true } }
		while #stack > 0 do
			local item = table.remove(stack) :: { any }
			local i, depth, shown = item[1], item[2], item[3]
			if not seen[i] then
				seen[i] = true
				local p = procs[i]
				local klist = kids[i]
				local hasKids = #klist > 0
				local isShut = hasKids and (not filtered) and (st.shut[p.pid] == true)
				if shown then
					local idx = #arranged + 1
					arranged[idx] = {
						proc = p,
						pid = p.pid,
						depth = depth,
						kids = hasKids,
						helpers = #klist,
						shut = isShut,
						context = not matched[i],
					}
					rowOfPid[p.pid] = idx
				end
				local open = shown and (filtered or not (st.shut[p.pid] == true))
				for k = #klist, 1, -1 do
					table.insert(stack, { klist[k], depth + 1, open })
				end
			end
		end
	end
	for _, r in roots do
		walk(r)
	end
	local stray = {}
	for i = 1, #procs do
		if kept[i] and not seen[i] then
			table.insert(stray, i)
		end
	end
	if #stray > 0 then
		table.sort(stray, orderCmp)
		for _, i in stray do
			walk(i)
		end
	end
end

local function descendantsOf(pid: number): { any }
	if not snap or not snap.procs then
		return {}
	end
	local children: { [number]: { any } } = {}
	for _, p in snap.procs do
		if p.parent and p.parent ~= p.pid then
			if not children[p.parent] then
				children[p.parent] = {}
			end
			table.insert(children[p.parent], p)
		end
	end
	local out = {}
	local seen = { [pid] = true }
	local queue = { pid }
	local head = 1
	while head <= #queue do
		local cur = queue[head]
		head += 1
		local list = children[cur]
		if list then
			for _, child in list do
				if not seen[child.pid] then
					seen[child.pid] = true
					table.insert(out, child)
					table.insert(queue, child.pid)
				end
			end
		end
	end
	return out
end

-- ------------------------------------------------------------------- selection & actions

local function selectedPids(): { number }
	local out = {}
	for pid in pairs(st.selected) do
		if rowOfPid[pid] then
			table.insert(out, pid)
		end
	end
	table.sort(out)
	return out
end

local function pickedProcs(): { any }
	local indices = {}
	for pid in pairs(st.selected) do
		local idx = rowOfPid[pid]
		if idx then
			table.insert(indices, idx)
		end
	end
	table.sort(indices)
	local out = {}
	for _, idx in indices do
		table.insert(out, arranged[idx].proc)
	end
	return out
end

local function reconcileSample()
	if not snap then
		st.selected = {}
		st.cursor = nil
		st.anchor = nil
		return
	end
	local byPid = {}
	for _, p in snap.procs do
		byPid[p.pid] = p
	end
	if st.lastSeq ~= snap.seq then
		st.lastSeq = snap.seq
		for pid, born in pairs(st.selected) do
			local p = byPid[pid]
			if not p or (born ~= 0 and p.born ~= born) then
				st.selected[pid] = nil
			end
		end
		if st.cursor and not byPid[st.cursor] then
			st.cursor = nil
		end
		if st.anchor and not byPid[st.anchor] then
			st.anchor = nil
		end
		if st.page then
			local p = byPid[st.page.pid]
			if p then
				table.insert(st.page.cpu, p.cpu)
				if #st.page.cpu > HISTORY then
					table.remove(st.page.cpu, 1)
				end
				st.page.seq = snap.seq
				st.page.gone = false
			else
				st.page.gone = true
			end
		end
	end
	local settings = snap.settings
	if settings then
		if settings.pops > st.lastPops then
			st.lastPops = settings.pops
			st.page = nil
		end
		if settings.filter and settings.filter[1] > st.lastFilterSeq then
			st.lastFilterSeq = settings.filter[1]
			st.query = string.lower(settings.filter[2] or "")
			st.typing = false
		end
	end
end

local function pick(pid: number, mode: string)
	local p = procByPid[pid]
	if not p or not rowOfPid[pid] then
		return
	end
	if mode == "replace" then
		st.selected = { [pid] = p.born }
		st.cursor = pid
		st.anchor = pid
	elseif mode == "toggle" then
		if st.selected[pid] then
			st.selected[pid] = nil
		else
			st.selected[pid] = p.born
		end
		st.cursor = pid
		st.anchor = pid
	elseif mode == "extend" then
		local toIdx = rowOfPid[pid]
		local fromIdx = (st.anchor and rowOfPid[st.anchor]) or toIdx
		local lo = math.min(fromIdx, toIdx)
		local hi = math.max(fromIdx, toIdx)
		st.selected = {}
		for i = lo, hi do
			local r = arranged[i]
			if r then
				st.selected[r.pid] = r.proc.born
			end
		end
		st.cursor = pid
	end
end

local function syncToCapAndWindow(ui)
	computeArrangement()
	-- The table's rows, packed as `pid:depth:helpers:flags` (kids 1, shut 2,
	-- context 4, on 8, cur 16) and joined by commas. Sent only when they
	-- change: a new sample restamps the host's rows by itself.
	local packed = table.create(#arranged)
	local readRows = {}
	for i, r in arranged do
		local on = st.selected[r.pid] ~= nil
		local cur = st.cursor == r.pid
		local flags = (if r.kids then 1 else 0)
			+ (if r.shut then 2 else 0)
			+ (if r.context then 4 else 0)
			+ (if on then 8 else 0)
			+ (if cur then 16 else 0)
		packed[i] = string.format("%d:%d:%d:%d", r.pid, r.depth, r.helpers, flags)
		if i <= PROJECTED_ROWS then
			local p = r.proc
			table.insert(readRows, {
				pid = p.pid,
				parent = p.parent,
				name = p.name,
				user = p.user,
				state = p.state,
				cpu = p.cpu,
				memory = p.memory,
				threads = p.threads,
				depth = r.depth,
			})
		end
	end
	local rows = table.concat(packed, ",")
	if rows ~= lastSyncedRows then
		lastSyncedRows = rows
		ui.cap.call("procs", "sync", { rows = rows })
	end
	local picked = pickedProcs()
	local first = picked[1]
	local selList = selectedPids()
	local settings = (snap and snap.settings) or {}
	local block = settings.block or { sort = "cpu", descending = true, tree = false }
	local mirror = {
		sampled = snap and snap.sampled == true or false,
		sort = block.sort or "cpu",
		descending = block.descending ~= false,
		tree = block.tree == true,
		filter = st.query,
		total = #arranged,
		selected = selList,
		selectedCount = #picked,
		first = if first then { pid = first.pid, born = first.born, name = first.name } else nil,
		totals = snap and snap.totals,
		rows = readRows,
		page = if st.page then { st.page.pid, st.page.name } else nil,
	}
	local encoded = jsonEncode(mirror)
	if encoded ~= lastMirrorJson then
		lastMirrorJson = encoded
		ui.publish.sync(encoded)
	end
end

-- ------------------------------------------------------------------- frame builder

local function buildMeters(): any
	if not snap or not snap.totals then
		return nil
	end
	local t = snap.totals
	local history = snap.history or {}
	local still = #history < 2
	local function sortByLabel(colCode: string): string
		local col = colByCode[colCode]
		local lbl = if col then string.gsub(col.label, "^%% ", "") else colCode
		return fill(labels.sortByCard or "Sort by __VAL__", "__VAL__", lbl)
	end
	local function traceAt(idx: number): { number }
		local out = {}
		local skip = math.max(0, #history - HISTORY)
		for i = skip + 1, #history do
			local val = math.clamp(history[i][idx] or 0, 0, 1)
			table.insert(out, math.floor(val * 1000 + 0.5) / 1000)
		end
		return out
	end
	local used = formatSize(t.memoryUsed)
	local total = formatSize(t.memoryTotal)
	local memShare = if #history > 0 then (history[#history][3] or 0) else 0
	local swapStr = ""
	if t.swapTotal > 0 then
		local s = string.gsub(labels.swapOf or "__U__ / __T__", "__U__", formatSize(t.swapUsed))
		swapStr = string.gsub(s, "__T__", formatSize(t.swapTotal))
	end
	local memTitle = string.gsub(labels.memTitle or "__USED__ __SWAP__", "__USED__", used .. " / " .. total)
	memTitle = string.gsub(memTitle, "__SWAP__", swapStr)
	local sum = string.gsub(labels.procsCount or "__N__ processes", "__N__", tostring(#snap.procs))
	if t.load then
		sum ..= string.format(" · load %.2f %.2f %.2f", t.load[1], t.load[2], t.load[3])
	end
	local sumTitle: string? = nil
	if t.uptime and t.uptime >= 60 then
		sumTitle = string.gsub(labels.upTitle or "up __VAL__", "__VAL__", formatAge(t.uptime, true))
	end
	local cpuTitle = string.gsub(labels.cpuTitle or "__VAL__% of __C__ cores", "__VAL__", string.format("%.1f", t.cpu))
	cpuTitle = string.gsub(cpuTitle, "__C__", tostring(t.cores or 0))
	local gpuObj = nil
	if t.gpu ~= nil then
		gpuObj = {
			value = string.format("%.0f", t.gpu),
			title = string.gsub(labels.gpuTitle or "GPU __VAL__%", "__VAL__", string.format("%.1f", t.gpu)),
			share = math.clamp(t.gpu, 0, 100),
			still = still,
			trace = traceAt(2),
			sortBy = sortByLabel("gpu"),
		}
	end
	return {
		cpu = {
			value = string.format("%.0f", t.cpu),
			title = cpuTitle,
			share = math.clamp(t.cpu, 0, 100),
			still = still,
			trace = traceAt(1),
			sortBy = sortByLabel("cpu"),
		},
		memory = {
			value = used,
			sub = string.gsub(labels.ofTotal or "of __VAL__", "__VAL__", total),
			title = memTitle,
			share = memShare * 100,
			fill = memShare,
			high = memShare >= 0.9,
			sortBy = sortByLabel("memory"),
		},
		gpu = gpuObj,
		sum = sum,
		sumTitle = sumTitle,
	}
end

local function buildDetail(picked: { any }): any
	if not snap or #picked == 0 then
		return nil
	end
	local first = picked[1]
	local allStopped = true
	for _, p in picked do
		if p.state ~= "stopped" then
			allStopped = false
			break
		end
	end
	if #picked == 1 then
		return {
			count = 1,
			icon = first.icon,
			name = first.name,
			facts = processFacts(first),
			line = commandLine(first),
			stopped = allStopped,
		}
	end
	local cpuSum, memSum = 0, 0
	local names = {}
	for i, p in picked do
		cpuSum += p.cpu
		memSum += p.memory
		if i <= 12 then
			table.insert(names, p.name)
		end
	end
	local factsStr = string.gsub(labels.selFacts or "__C__% CPU · __M__", "__C__", formatShare(cpuSum))
	factsStr = string.gsub(factsStr, "__M__", formatSize(memSum))
	return {
		count = #picked,
		icon = first.icon,
		name = string.gsub(labels.procsCount or "__N__ processes", "__N__", tostring(#picked)),
		facts = factsStr,
		line = table.concat(names, ", "),
		stopped = allStopped,
	}
end

local function buildPage(settings: any): any
	if not st.page or not snap then
		return nil
	end
	local page = st.page
	local p = procByPid[page.pid]
	local stopped = p ~= nil and p.state == "stopped"
	local sub, value, facts, line, title
	if p then
		local helpers = descendantsOf(p.pid)
		local mem = formatSize(p.memory)
		if #helpers > 0 then
			local allMem = p.memory
			for _, h in helpers do
				allMem += h.memory
			end
			local s = string.gsub(labels.withHelpers or "__M__ (__ALL__ total)", "__M__", mem)
			mem = string.gsub(s, "__ALL__", formatSize(allMem))
		end
		local none = "—"
		local ago = if p.started > 0 and snap.now then formatAge(snap.now - p.started, false) else none
		facts = {
			mem,
			tostring(#helpers),
			p.user or none,
			stateLabel(p.state),
			ago,
			if p.threads then tostring(p.threads) else none,
		}
		local s = string.gsub(labels.pagePid or "PID __PID____ST__", "__PID__", tostring(p.pid))
		sub = string.gsub(s, "__ST__", if stopped then " · stopped" else "")
		value = formatShare(p.cpu) .. "%"
		line = commandLine(p)
		title = processFacts(p)
	else
		sub = string.gsub(string.gsub(labels.pagePid or "PID __PID____ST__", "__PID__", tostring(page.pid)), "__ST__", "")
		value = ""
		facts = {}
		line = ""
		title = ""
	end
	local peak = 100.0
	for _, c in page.cpu do
		if c > peak then
			peak = c
		end
	end
	local trace = {}
	for _, c in page.cpu do
		table.insert(trace, math.floor(math.clamp(c / peak, 0, 1) * 1000 + 0.5) / 1000)
	end
	local ivIdx = math.clamp((settings.interval or 0) + 1, 1, #INTERVALS)
	return {
		pid = page.pid,
		name = page.name,
		sub = sub,
		value = value,
		span = formatSpan(INTERVALS[ivIdx]),
		trace = trace,
		facts = facts,
		line = line,
		title = title,
		gone = page.gone,
		stopped = stopped,
		profile = settings.profile == true,
	}
end

local function buildFrame(): any
	local settings = (snap and snap.settings) or {
		block = { sort = "cpu", descending = true, tree = false },
		paused = false,
		interval = 1,
		phone = false,
		profile = false,
		stoppable = true,
		window_copies = false,
	}
	local block = settings.block or { sort = "cpu", descending = true, tree = false }
	local picked = pickedProcs()
	local note = nil
	if snap and snap.sampled then
		if #arranged == 0 then
			note = labels.noMatch
		end
	else
		note = (snap and snap.note) or labels.reading
	end
	local found = 0
	for _, r in arranged do
		if not r.context then
			found += 1
		end
	end
	local sortCode = block.sort or "cpu"
	local col = colByCode[sortCode]
	local by = if col then string.gsub(col.label, "^%% ", "") else sortCode
	local sortTitle = fill(labels.sortByTitle or "Sort by __BY__ (__ORD__)", "__BY__", by)
	sortTitle = fill(sortTitle, "__ORD__", if block.descending ~= false then (labels.biggestFirst or "biggest first") else (labels.smallestFirst or "smallest first"))
	local ivIdx = math.clamp((settings.interval or 0) + 1, 1, #INTERVALS)
	local detail = buildDetail(picked)
	return {
		phone = settings.phone == true,
		stride = if settings.phone then PHONE_ROW_HEIGHT else ROW_HEIGHT,
		history = HISTORY,
		tree = block.tree == true,
		sort = sortCode,
		descending = block.descending ~= false,
		query = st.query,
		found = found,
		typing = st.typing,
		note = note,
		every = formatEvery(INTERVALS[ivIdx]),
		paused = settings.paused == true,
		pauseLabel = if settings.paused then labels.resumeUpdates else labels.pauseUpdates,
		filterLabel = if st.query == "" then labels.filter else fill(labels.filterOf or "Filter: __VAL__", "__VAL__", st.query),
		sortLabel = by,
		sortTitle = sortTitle,
		meters = buildMeters(),
		detail = detail,
		count = #picked,
		profile = (detail ~= nil and detail.count == 1) and (settings.profile == true),
		stoppable = settings.stoppable ~= false,
		copyKeys = not (settings.window_copies == true),
		page = if settings.phone then buildPage(settings) else nil,
	}
end

-- ------------------------------------------------------------------- window sends

local function sendJson(ui, op: string, payload: any?)
	if payload == nil then
		ui.send("procs", op, "")
	elseif type(payload) == "table" then
		ui.send("procs", op, jsonEncode(payload))
	else
		ui.send("procs", op, tostring(payload))
	end
end

local function pointer(ev): { [string]: any }
	return { x = ev.clientX or 0, y = ev.clientY or 0 }
end

local function targetListFor(pids: { number }?): ({ any }, { [string]: any }?)
	local list = {}
	if pids then
		for _, pid in pids do
			local p = procByPid[pid]
			if p then
				table.insert(list, p)
			end
		end
	else
		list = pickedProcs()
	end
	if #list == 0 then
		return {}, nil
	end
	local first = list[1]
	local own = snap and snap.own
	local hasOwn = false
	local allStopped = true
	local targets = {}
	for _, p in list do
		if own and p.pid == own then
			hasOwn = true
		end
		if p.state ~= "stopped" then
			allStopped = false
		end
		table.insert(targets, { pid = p.pid, born = p.born, name = p.name })
	end
	local helpers = {}
	if #list == 1 then
		for _, h in descendantsOf(first.pid) do
			table.insert(helpers, { h.pid, h.name, h.born })
		end
	end
	return list, {
		count = #list,
		own = hasOwn,
		stopped = allStopped,
		first = {
			pid = first.pid,
			born = first.born,
			name = first.name,
			exe = first.exe,
			cmd = commandLine(first),
		},
		helpers = helpers,
		targets = targets,
	}
end

local function sendQuit(ui, pids: { number }?, force: boolean)
	local _, payload = targetListFor(pids)
	if payload then
		payload.force = force
		sendJson(ui, "quit", payload)
	end
end

local function sendStop(ui, pids: { number }?)
	local _, payload = targetListFor(pids)
	if payload then
		sendJson(ui, "stop", payload)
	end
end

local function sendMenu(ui, pids: { number }?, ev: any)
	local _, payload = targetListFor(pids)
	if payload then
		payload.x = ev.clientX or 0
		payload.y = ev.clientY or 0
		sendJson(ui, "menu", payload)
	end
end

local function sendProfile(ui, pids: { number }?)
	local list = targetListFor(pids)
	if #list == 1 then
		sendJson(ui, "profile", { pid = list[1].pid, name = list[1].name })
	end
end

local function sendCopy(ui, pids: { number }?)
	local list = targetListFor(pids)
	if #list == 0 then
		return
	end
	local lines = {}
	for _, p in list do
		table.insert(lines, tostring(p.pid) .. "\t" .. p.name .. "\t" .. commandLine(p))
	end
	sendJson(ui, "copy", { text = table.concat(lines, "\n"), count = #lines })
end

-- ------------------------------------------------------------------- interactions

local refreshAndRender

local function clearFilter(ui)
	typed = ""
	st.query = ""
	st.typing = false
	v.field(ui, "filter", "")
	refreshAndRender(ui)
end

local function rowOf(target: string?): (number?, string?)
	if not target then
		return nil, nil
	end
	local key, pid = string.match(target, "^(list#(%d+))")
	if not pid then
		return nil, nil
	end
	return tonumber(pid), key
end

local function keymap(any: boolean, copy: boolean)
	local slot = (if any then 1 else 0) + (if copy then 2 else 0)
	local map = keymaps[slot]
	if map then
		return map
	end
	map = {}
	for _, step in STEPS do
		map[step] = step
		map["shift+" .. step] = step
	end
	map.left = "left"
	map.right = "right"
	map["/"] = { action = "find", label = labels.filterProcesses, category = labels.processes }
	if any then
		map.escape = "clear"
		map.backspace = { action = "quit", label = labels.quit, category = labels.processes }
		map.delete = "quit"
		map["cmd+backspace"] = { action = "force", label = labels.forceQuit, category = labels.processes }
		map["cmd+delete"] = "force"
	end
	if copy then
		map["cmd+c"] = { action = "copy", label = labels.copy, category = labels.processes }
	end
	keymaps[slot] = table.freeze(map)
	return keymaps[slot]
end

local function closeSwipe(ui)
	local was = swiped
	if was then
		swiped = nil
		if v.has(was) then
			ui.swipe(was, CLOSE)
		end
	end
end

local function stepSelection(ui, stepName: string, extend: boolean)
	if #arranged == 0 then
		return
	end
	local settings = (snap and snap.settings) or {}
	local page = if settings.page_rows and settings.page_rows > 0 then settings.page_rows else PAGE_ROWS
	local curIdx = (st.cursor and rowOfPid[st.cursor]) or nil
	local targetIdx = 1
	if stepName == "up" then
		targetIdx = if curIdx then math.max(1, curIdx - 1) else #arranged
	elseif stepName == "down" then
		targetIdx = if curIdx then math.min(#arranged, curIdx + 1) else 1
	elseif stepName == "pageup" then
		targetIdx = if curIdx then math.max(1, curIdx - page) else #arranged
	elseif stepName == "pagedown" then
		targetIdx = if curIdx then math.min(#arranged, curIdx + page) else 1
	elseif stepName == "home" then
		targetIdx = 1
	elseif stepName == "end" then
		targetIdx = #arranged
	end
	local r = arranged[targetIdx]
	if r then
		pick(r.pid, if extend then "extend" else "replace")
		refreshAndRender(ui)
		ui.reveal("list", targetIdx - 1, "nearest")
	end
end

local function sideways(ui, right: boolean)
	local block = (snap and snap.settings and snap.settings.block) or {}
	if not block.tree or not st.cursor then
		return
	end
	local curIdx = rowOfPid[st.cursor]
	local r = curIdx and arranged[curIdx]
	if not r then
		return
	end
	if right then
		if r.kids and r.shut then
			st.shut[r.pid] = nil
			refreshAndRender(ui)
		elseif r.kids then
			local nxt = arranged[curIdx + 1]
			if nxt and nxt.depth > r.depth then
				pick(nxt.pid, "replace")
				refreshAndRender(ui)
				ui.reveal("list", curIdx, "nearest")
			end
		end
	else
		if r.kids and not r.shut then
			st.shut[r.pid] = true
			refreshAndRender(ui)
		elseif r.depth > 0 then
			for i = curIdx - 1, 1, -1 do
				if arranged[i].depth < r.depth then
					pick(arranged[i].pid, "replace")
					refreshAndRender(ui)
					ui.reveal("list", i - 1, "nearest")
					break
				end
			end
		end
	end
end

local function foldRow(ui, pid: number)
	local idx = rowOfPid[pid]
	local r = idx and arranged[idx]
	if not r or not r.kids then
		return
	end
	if st.shut[pid] then
		st.shut[pid] = nil
	else
		st.shut[pid] = true
	end
	refreshAndRender(ui)
end

local function openPage(ui, pid: number)
	local p = procByPid[pid]
	if not p then
		return
	end
	st.page = {
		pid = pid,
		name = p.name,
		cpu = { p.cpu },
		seq = if snap then snap.seq else 0,
		gone = false,
	}
	pick(pid, "replace")
	refreshAndRender(ui)
end

local function rowSwipe(ui, key: string, value: string)
	local pid = rowOf(key)
	local verb = string.match(value, "^(%a+)")
	if verb == "begin" and swiped and swiped ~= key then
		closeSwipe(ui)
	elseif verb == "open" then
		swiped = key
	elseif verb == "close" or verb == "cancel" then
		if swiped == key then
			swiped = nil
		end
	elseif verb == "commit" and pid then
		if swiped == key then
			swiped = nil
		end
		sendQuit(ui, { pid }, false)
	end
end

local function listClick(ui, ev)
	local pid, key = rowOf(ev.target)
	if not pid then
		return
	end
	if swiped then
		local was = swiped
		closeSwipe(ui)
		local which = ev.target and string.match(ev.target, "/sw/(%a)")
		if which and was == key then
			sendQuit(ui, { pid }, which == "f")
		end
		return
	end
	if ev.target and string.match(ev.target, "/tw$") then
		foldRow(ui, pid)
		return
	end
	if frame.phone then
		openPage(ui, pid)
		return
	end
	local mode = if ev.primary then "toggle" elseif ev.shift then "extend" else "replace"
	pick(pid, mode)
	refreshAndRender(ui)
end

local function context(ui, ev)
	local t = ev.target or ""
	if t == "filter" or string.sub(t, 1, 7) == "root/bp" or string.sub(t, 1, 9) == "root/page" then
		return
	end
	local pid, key = rowOf(t)
	closeSwipe(ui)
	if not pid then
		sendJson(ui, "paneMenu", pointer(ev))
		return
	end
	local row = key and v.slot(key)
	if row and row.on then
		sendMenu(ui, nil, ev)
	else
		pick(pid, "replace")
		refreshAndRender(ui)
		sendMenu(ui, { pid }, ev)
	end
end

local LIST_ON = table.freeze({
	click = listClick,
	dblclick = function(ui, ev)
		local pid = rowOf(ev.target)
		if pid and not frame.phone then
			foldRow(ui, pid)
		end
	end,
	keydown = function(ui, ev)
		local key = ev.value
		if not ev.primary and not ev.secondary and not ev.alt and utf8.len(key) == 1 and key ~= " " then
			ui.focus("filter")
		end
	end,
	shortcut = function(ui, ev)
		local a = ev.value
		if a == "find" then
			ui.focus("filter")
		elseif a == "quit" or a == "force" then
			sendQuit(ui, nil, a == "force")
		elseif a == "copy" then
			sendCopy(ui, nil)
		elseif a == "clear" then
			st.selected = {}
			st.cursor = nil
			st.anchor = nil
			refreshAndRender(ui)
		elseif a == "left" or a == "right" then
			sideways(ui, a == "right")
		else
			stepSelection(ui, a, ev.shift == true)
		end
	end,
})

local FILTER_ON = table.freeze({
	input = function(ui, ev)
		if ev.value == "" and typed ~= "" then
			clearFilter(ui)
			ui.focus("list")
			return
		end
		typed = ev.value
		st.query = string.lower(ev.value)
		st.typing = true
		refreshAndRender(ui)
		if #arranged > 0 then
			ui.reveal("list", 0, "nearest")
		end
	end,
	focus = function(ui)
		st.typing = true
		refreshAndRender(ui)
	end,
	blur = function(ui)
		st.typing = false
		if typed ~= "" then
			sendJson(ui, "haptic", { kind = "light" })
		end
		refreshAndRender(ui)
	end,
	shortcut = function(ui, ev)
		if ev.value == "clear" then
			clearFilter(ui)
		elseif next(st.selected) == nil and arranged[1] then
			pick(arranged[1].pid, "replace")
			refreshAndRender(ui)
		end
		ui.focus("list")
	end,
})

-- ------------------------------------------------------------------- parts

local function meter(parent, code: string, label: string, m)
	local c = m and m[code]
	local base = "pr-m tp-press " .. code
	local phone = frame.phone == true
	local node = kit.el(parent, code, "div", {
		class = if m == nil then base elseif c == nil then base .. " none" else base .. (if c.still then " still" else "") .. (if c.high then " high" else ""),
		title = c and c.title,
		["--p"] = c and (c.share .. "%"),
		role = phone and "button",
		["aria-label"] = phone and c and c.sortBy,
		on = {
			click = function(ui)
				if frame.phone then
					sendJson(ui, "sort", { column = code })
				end
			end,
		},
	})
	local head = kit.el(node, "h", "span", { class = "pr-mh" })
	kit.el(head, "l", "span", { class = "pr-ml", text = label })
	kit.el(head, "v", "span", { class = "pr-mv", text = c and c.value })
	kit.el(head, "x", "span", { class = "pr-mx", text = c and c.sub })
	if code == "memory" then
		local track = kit.el(node, "bar", "div", { class = "pr-bar" })
		kit.el(track, "fill", "div", { class = "kit-meter-fill", ["--v"] = c and tostring(c.fill) })
	elseif c and c.trace then
		kit.chart(node, "trace", { class = "pr-trace", ["aria-hidden"] = "true" }, c.trace, METER_TRACE, frame.history, "span")
	else
		kit.el(node, "trace", "span", { class = "pr-trace", ["aria-hidden"] = "true" })
	end
end

local function bar(top, f)
	local b = kit.el(top, "bar", "div", { class = "pr-bar-row" })
	local meters = kit.el(b, "meters", "div", { class = "pr-meters" })
	for _, code in METERS do
		meter(meters, code, labels[code], f.meters)
	end
	kit.el(b, "sum", "span", { class = "pr-sum", text = f.meters and f.meters.sum, title = f.meters and f.meters.sumTitle })
	kit.el(b, "sp", "span", { class = "pr-sp" })
	kit.segmented(
		kit.el(b, "modes", "span", { class = "pr-modes" }),
		"seg",
		{ class = "seg mode-seg", ["aria-label"] = labels.showAs },
		modes,
		if f.tree then "tree" else "list",
		function(ui, mode)
			sendJson(ui, "tree", { on = mode == "tree" })
		end
	)
	kit.button(b, "speed", {
		class = "btn sm quiet pr-speed",
		["aria-label"] = labels.interval,
		title = labels.interval,
		text = f.every,
		on = {
			click = function(ui, ev)
				sendJson(ui, "interval", pointer(ev))
			end,
		},
	})
	kit.button(b, "pause", {
		class = if f.paused then "icon-btn pr-pause on" else "icon-btn pr-pause",
		title = f.pauseLabel,
		["aria-label"] = f.pauseLabel,
		on = {
			click = function(ui)
				sendJson(ui, "pause")
			end,
		},
	}, if f.paused then "play" else "pause")
end

local function chips(top, f, filtering: boolean)
	local row = kit.el(kit.toolbar(top, "chips", { class = "pr-chips", ["aria-label"] = labels.arrange }), "row", "div", { class = "pr-chrow" })
	kit.button(row, "filter", {
		class = if filtering then "pr-chip tp-press tp-btn on" else "pr-chip tp-press tp-btn",
		["aria-label"] = f.filterLabel,
		on = {
			click = function(ui)
				ui.focus("filter")
			end,
		},
	}, "search", if filtering then f.query else labels.filter, CHIP)
	kit.button(row, "clear", {
		class = "pr-chip pr-chip-x tp-press tp-btn",
		["aria-label"] = labels.clearFilter,
		hidden = not filtering,
		on = { click = clearFilter },
	}, "x")
	kit.button(row, "sort", {
		class = "pr-chip tp-press tp-btn",
		["aria-label"] = f.sortTitle,
		on = {
			click = function(ui, ev)
				sendJson(ui, "sortMenu", pointer(ev))
			end,
		},
	}, "list-ordered", f.sortLabel or "", CHIP)
	kit.el(row, "sp", "span", { class = "pr-chsp" })
	for i = #modes, 1, -1 do
		local mode = modes[i]
		local tree = mode.id == "tree"
		kit.toggle(row, mode.id, {
			class = "pr-chip pr-mode tp-press tp-btn",
			["aria-label"] = mode.label,
			on = {
				click = function(ui)
					sendJson(ui, "tree", { on = tree })
				end,
			},
		}, tree == (f.tree == true), mode.id, mode.label, CHIP)
	end
end

local function headers(top, f)
	local head = kit.el(top, "head", "div", { class = "pr-head", role = "row" })
	for _, c in columns do
		local code = c.code
		local on = code == f.sort
		kit.button(head, code, {
			class = "pr-h table-column " .. code .. (if on then " on" else "") .. (if on and not f.descending then " up" else ""),
			role = "columnheader",
			title = c.title,
			["aria-sort"] = if on then (if f.descending then "descending" else "ascending") else "none",
			on = {
				click = function(ui)
					sendJson(ui, "sort", { column = code })
				end,
			},
		}, "chev", c.label)
	end
end

local function tableOf(root, top, f, filtering: boolean)
	local tbl = kit.el(top, "table", "div", { class = "pr-table" })
	kit.place(root, "list", tbl, "div", {
		class = "pr-list",
		role = "grid",
		["aria-label"] = labels.processes,
		tabindex = "0",
		vlist = f.stride and { handle = handle, stride = f.stride },
		keys = keymap(f.detail ~= nil, f.copyKeys == true),
		on = LIST_ON,
	})
	kit.el(tbl, "note", "div", { class = "pr-note", text = f.note })
	local typing = f.typing == true
	local find = kit.search(tbl, "find", {
		class = "pr-find search-field" .. (if filtering or typing then " on" else "") .. (if typing then " typing" else ""),
	}, "filter", {
		class = "",
		type = "text",
		placeholder = labels.filter,
		["aria-label"] = labels.filterProcesses,
		value = if typing then nil else (f.query or ""),
		keys = FILTER_KEYS,
		on = FILTER_ON,
	}, nil, root)
	kit.el(find, "count", "span", { class = "pr-count", text = if filtering then tostring(f.found) else "" })
end

local function foot(top, f)
	local d = f.detail
	local box = kit.el(top, "foot", "div", { class = if d then "pr-foot on" else "pr-foot" })
	kit.el(box, "ic", "span", { class = "pr-fic", ["aria-hidden"] = "true", icon = d and d.icon })
	local main = kit.el(box, "main", "div", { class = "pr-fmain" })
	if d then
		kit.detail(main, "d", { name = d.name, facts = d.facts, detail = d.line }, DETAIL)
	end
	kit.button(box, "profile", {
		class = if f.profile then "btn sm quiet" else "btn sm quiet none",
		title = labels.profileTitle,
		on = {
			click = function(ui)
				sendProfile(ui, nil)
			end,
		},
	}, "flame", labels.profile)
	kit.button(box, "stop", {
		class = if f.stoppable then "btn sm quiet" else "btn sm quiet none",
		title = if d and d.stopped then labels.continueTitle else labels.stopTitle,
		text = if d and d.stopped then labels.continue else labels.stop,
		on = {
			click = function(ui)
				sendStop(ui, nil)
			end,
		},
	})
	local quit = kit.button(box, "quit", {
		class = "btn sm quiet",
		title = labels.quitTitle,
		on = {
			click = function(ui)
				sendQuit(ui, nil, false)
			end,
		},
	}, nil, labels.quit)
	kit.kbds(quit, "k", quitKeys)
	local force = kit.button(box, "force", {
		class = "btn sm quiet pr-danger",
		title = labels.forceQuitTitle,
		on = {
			click = function(ui)
				sendQuit(ui, nil, true)
			end,
		},
	}, nil, labels.forceQuit)
	kit.kbds(force, "k", forceKeys)
end

local function pill(top, f)
	local acts = {}
	if f.page then
		local pid = f.page.pid
		table.insert(acts, {
			key = "profile",
			label = labels.profile,
			glyph = "flame",
			off = f.page.gone or not f.page.profile,
			press = function(ui)
				sendProfile(ui, { pid })
			end,
		})
		if f.stoppable then
			local stopped = f.page.stopped
			table.insert(acts, {
				key = "stop",
				label = if stopped then labels.continue else labels.stop,
				glyph = if stopped then "play" else "pause",
				off = f.page.gone,
				press = function(ui)
					sendStop(ui, { pid })
				end,
			})
		end
		table.insert(acts, {
			key = "quit",
			label = labels.quitPage,
			primary = true,
			off = f.page.gone,
			press = function(ui)
				sendQuit(ui, { pid }, false)
			end,
			hold = function(ui)
				sendQuit(ui, { pid }, true)
			end,
		})
	else
		table.insert(acts, {
			key = "pause",
			label = if f.paused then labels.resume else labels.pause,
			glyph = if f.paused then "play" else "pause",
			press = function(ui)
				sendJson(ui, "pause")
			end,
		})
		table.insert(acts, {
			key = "interval",
			label = f.every or "",
			glyph = "clock",
			press = function(ui, ev)
				sendJson(ui, "interval", pointer(ev))
			end,
		})
		table.insert(acts, { key = "live", note = if f.paused then labels.paused else labels.live })
	end
	local bp = kit.toolbar(top, "bp", { class = if #acts == 0 then "bp empty" else "bp", ["aria-label"] = labels.actions })
	local row = kit.el(kit.el(bp, "pill", "div", { class = "bp-pill" }), "acts", "div", { class = "bp-acts" })
	local gap = false
	for _, a in acts do
		if (a.note or a.primary) and not gap then
			kit.el(row, "gap", "span", { class = "bp-gap" })
			gap = true
		end
		if a.note then
			kit.el(row, a.key, "span", { class = "bp-note", role = "status", text = a.note })
		else
			kit.button(row, a.key, {
				class = "tp-press tp-btn " .. (if a.primary then "bp-go" else "bp-act") .. (if a.hold then " bp-hold" else ""),
				["aria-label"] = a.label,
				["data-key"] = a.key,
				disabled = a.off == true,
				on = if a.off then nil else { click = a.press, contextmenu = a.hold },
			}, a.glyph, a.label, PILL)
		end
	end
end

local function pageView(top, p)
	local box = kit.el(top, "page" .. p.pid, "div", {
		class = if p.gone then "pr-pin pr-in gone" else "pr-pin pr-in",
		role = "region",
		["aria-label"] = p.name,
		title = p.title,
	})
	local head = kit.el(box, "h", "div", { class = "pr-ph" })
	kit.el(head, "hs", "span", { class = "pr-phs" })
	local t = kit.el(head, "t", "div", { class = "pr-pt" })
	kit.el(t, "n", "h2", { class = "pr-pn", text = p.name })
	kit.el(t, "s", "span", { class = "pr-ps", text = p.sub })
	kit.button(head, "more", {
		class = "pr-pmore tp-press tp-btn",
		["aria-label"] = labels.more,
		on = {
			click = function(ui, ev)
				sendMenu(ui, { p.pid }, ev)
			end,
		},
	}, "more")
	local scroll = kit.el(box, "scroll", "div", { class = "pr-pscroll" })
	local card = kit.el(scroll, "card", "div", { class = "pr-pcard" })
	local ch = kit.el(card, "ch", "div", { class = "pr-pch" })
	kit.el(ch, "cl", "span", { class = "pr-pcl", text = p.span })
	kit.el(ch, "cv", "span", { class = "pr-pcv", text = p.value })
	kit.chart(card, "trace", { class = "pr-trace", ["aria-hidden"] = "true" }, p.trace, PAGE_TRACE, frame.history, "span")
	kit.el(scroll, "fh", "h3", { class = "ps-section", text = labels.facts })
	local facts = {}
	for i, label in labels.pageFacts do
		facts[i] = { id = i, label = label, value = p.facts[i] or "" }
	end
	kit.facts(scroll, "facts", { class = "ps-group", role = "group", ["aria-label"] = labels.facts }, facts, FACTS)
	local cmdh = kit.el(scroll, "cmdh", "div", { class = "pr-pcmdh" })
	kit.el(cmdh, "cmdt", "h3", { class = "ps-section", text = labels.commandLine })
	kit.button(cmdh, "copy", {
		class = "pr-copy tp-press tp-btn",
		["data-key"] = "copy-cmd",
		on = {
			click = function(ui)
				sendJson(ui, "copyLine", { text = p.line })
			end,
		},
	}, nil, labels.copy)
	kit.el(scroll, "cmd", "div", { class = "pr-pcmd", text = p.line })
end

local function draw(root, f)
	kit.style(root, LOOK)
	local phone = f.phone == true
	local filtering = (f.query or "") ~= ""
	local top = kit.el(root, "root", "div", {
		class = "tn-procs" .. (if f.tree then "" else " flat") .. (if phone then " ph" else "") .. (if f.note then " noted" else ""),
		role = "region",
		["aria-label"] = labels.processes,
		on = { contextmenu = context },
	})
	bar(top, f)
	chips(top, f, filtering)
	headers(top, f)
	tableOf(root, top, f, filtering)
	foot(top, f)
	pill(top, f)
	if phone and f.page then
		pageView(top, f.page)
	end
end

local function render(ui, f)
	if type(f) == "table" then
		frame = f
	end
	v.render(ui, "", nil, draw, frame)
	if not frame.phone then
		swiped = nil
	end
end

refreshAndRender = function(ui)
	syncToCapAndWindow(ui)
	render(ui, buildFrame())
end

local function drawRow(rowEl, r)
	kit.slot(rowEl).on = r.on == true
	kit.glyph(rowEl, "tw", "chev", "tw")
	kit.glyph(rowEl, "ic", r.icon, "pr-ic")
	local lbl = kit.el(rowEl, "lbl", "span", { class = "lbl", role = "gridcell" })
	kit.el(lbl, "n", "span", { class = "pr-n", text = r.name })
	kit.el(lbl, "a", "span", { class = "pr-a", text = formatArgs(r.cmd) })
	local helpersText = if r.shut and r.helpers and r.helpers > 0 then formatHelpers(r.helpers) else ""
	kit.el(lbl, "s", "span", { class = "pr-sub", text = helpersText })
	local memPct = if r.maxMemory and r.maxMemory > 0 then formatPct(r.memory / r.maxMemory) else 0
	local bars = { formatPct((r.cpu or 0) / 100.0), memPct }
	local cells = {
		pid = tostring(r.pid),
		user = r.user or "",
		cpu = formatShare(r.cpu or 0),
		memory = formatSize(r.memory or 0),
		gpu = if r.gpu ~= nil then formatShare(r.gpu) else "",
		threads = if r.threads ~= nil then tostring(r.threads) else "",
		disk = formatRate(r.disk or 0),
	}
	for _, c in COLUMNS do
		local barIdx = BAR[c]
		kit.el(rowEl, c, "span", {
			class = CELL[c],
			role = "gridcell",
			text = cells[c],
			["--p"] = barIdx and (tostring(bars[barIdx]) .. "%"),
		})
	end
	if frame.phone then
		kit.swipeActions(rowEl, "sw", { class = "pr-swl" }, rowActions, SWIPED)
	end
end

local function renderRow(ui, key: string, pid: number, r)
	local helpersText = if r.shut and r.helpers and r.helpers > 0 then formatHelpers(r.helpers) else ""
	local cls = "tree-row pr-row tp-press " .. stateClass(r.state or "other")
	if r.on then cls ..= " on" end
	if r.cur then cls ..= " cur" end
	if not r.kids then cls ..= " leaf" end
	if r.shut then cls ..= " shut" end
	if r.context then cls ..= " dim" end
	if r.own then cls ..= " own" end
	if helpersText ~= "" then cls ..= " subbed" end
	v.render(ui, key, {
		class = cls,
		role = "row",
		["aria-selected"] = if r.on then "true" else "false",
		["data-pid"] = tostring(pid),
		["aria-level"] = tostring((r.depth or 0) + 1),
		["aria-expanded"] = r.kids and (if r.shut then "false" else "true"),
		["--depth"] = tostring(r.depth or 0),
		swipe = if frame.phone then SWIPE else nil,
		on = rowOn,
	}, drawRow, r)
end

local function handleHostEvent(ui, ev): boolean
	if ev.key ~= "procs" then
		return false
	end
	local msg = jsonDecode(ev.value)
	if type(msg) ~= "table" then
		return true
	end
	local cmd = msg.cmd
	if cmd == "select" and type(msg.pid) == "number" then
		local idx = rowOfPid[msg.pid]
		if idx then
			pick(msg.pid, "replace")
			refreshAndRender(ui)
			ui.reveal("list", idx - 1, "nearest")
		end
	elseif cmd == "page" and type(msg.pid) == "number" then
		openPage(ui, msg.pid)
	elseif cmd == "pop_page" then
		if st.page then
			st.page = nil
			refreshAndRender(ui)
		end
	elseif cmd == "filter" and type(msg.text) == "string" then
		st.query = string.lower(msg.text)
		st.typing = false
		typed = msg.text
		refreshAndRender(ui)
	elseif cmd == "copy" then
		sendCopy(ui, nil)
	elseif cmd == "menu" then
		sendMenu(ui, nil, { clientX = msg.x or 0, clientY = msg.y or 0 })
	elseif cmd == "quit" then
		sendQuit(ui, nil, msg.force == true)
	end
	return true
end

local function copyKeyList(src: any, fallback: { string }): { string }
	if type(src) ~= "table" or #src == 0 then
		return fallback
	end
	local out = {}
	for i = 1, #src do
		out[i] = tostring(src[i])
	end
	return table.freeze(out)
end

local function applyKeys(data: any)
	if data and data.keys then
		quitKeys = copyKeyList(data.keys.quit, DEFAULT_QUIT_KEYS)
		forceKeys = copyKeyList(data.keys.forceQuit, DEFAULT_FORCE_KEYS)
	end
end

local function mount(ui, data)
	labels = data.labels
	applyKeys(data)
	columns = data.columns
	for _, c in columns do
		colByCode[c.code] = c
	end
	modes = table.freeze({
		table.freeze({ id = "list", label = labels.list }),
		table.freeze({ id = "tree", label = labels.tree }),
	})
	rowActions = table.freeze({
		table.freeze({ id = "q", class = "pr-swq", label = labels.quitShort, icon = "x" }),
		table.freeze({ id = "f", class = "pr-swf", label = labels.force, icon = "bolt" }),
	})
	rowOn = table.freeze({
		swipe = function(u, ev)
			rowSwipe(u, ev.key, ev.value)
		end,
	})
	handle = ui.cap.open("procs", {})
	ui.cap.subscribe("procs")
	if data and data.settings then
		ui.cap.call("procs", "settings", data.settings)
	end
	snap = ui.cap.request("procs", "snapshot")
	reconcileSample()
	refreshAndRender(ui)
end

local function update(ui, data)
	applyKeys(data)
	if data and data.settings then
		ui.cap.call("procs", "settings", data.settings)
	end
	snap = ui.cap.request("procs", "snapshot")
	reconcileSample()
	refreshAndRender(ui)
end

return {
	mount = mount,
	update = update,
	event = function(ui, ev)
		if handleHostEvent(ui, ev) then
			return
		end
		v.event(ui, ev)
	end,
	row = function(ui, _list, rowKey, key, record, _index)
		renderRow(ui, rowKey, key, record)
	end,
	retire = function(_ui, _list, rowKey, _key)
		v.forget(rowKey)
		if swiped == rowKey then
			swiped = nil
		end
	end,
	changed = function(ui, _handle, _revision)
		snap = ui.cap.request("procs", "snapshot")
		reconcileSample()
		refreshAndRender(ui)
	end,
	reply = function(_ui, _ticket, _ok, _value)
	end,
}
