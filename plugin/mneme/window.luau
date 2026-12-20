-- Window half: palette commands to open Mneme panes and an optional status
-- segment showing due cards and open wiki tasks.

local status: {
	cards_due: number?,
	tasks_open: number?,
	tasks_overdue: number?,
}? = nil

local function quote(s: string): string
	return "'" .. s:gsub("'", "'\\''") .. "'"
end

local function wiki_dir(): string
	local env = tern.getenv("MEMORY_DIR")
	if env and env ~= "" then
		return env
	end
	local home = tern.getenv("HOME") or ""
	return home .. "/wiki"
end

local function mneme_bin(): string
	local home = tern.getenv("HOME")
	if home and home ~= "" then
		local local_bin = home .. "/.local/bin/mneme"
		if tern.fs.exists(local_bin) then
			return local_bin
		end
	end
	return "mneme"
end

local function open_mneme(cx, tab: string)
	local cmd = quote(mneme_bin()) .. " tui --tab " .. tab
	cx.layout:new_tab({
		cwd = wiki_dir(),
		command = cmd,
	})
end

local function poll(notify_cx)
	if tern.runtime.os == "ios" then
		return
	end
	tern.process.run({ mneme_bin(), "status", "--json" }, { timeout_ms = 5000 }, function(result, _cx)
		if result.status == 0 then
			local ok, decoded = pcall(tern.json.decode, result.stdout)
			if ok and type(decoded) == "table" then
				status = decoded
				tern.chrome.refresh()
				if notify_cx then
					notify_cx:toast(
						"info",
						"Mneme refreshed",
						`{decoded.cards_due or 0} due · {decoded.tasks_open or 0} open tasks`
					)
				end
			end
		elseif notify_cx then
			notify_cx:toast("error", "Mneme refresh failed", result.stderr or "mneme status failed")
		end
		if not notify_cx then
			tern.timer(30000, function()
				poll(nil)
			end)
		end
	end)
end

tern.chrome.status(function(_pane)
	if status == nil then
		return nil
	end
	local due = status.cards_due or 0
	local tasks = status.tasks_open or 0
	if due == 0 and tasks == 0 then
		return nil
	end
	local text = if due > 0 and tasks > 0
		then `{due} due · {tasks} tasks`
		elseif due > 0 then `{due} due`
		else `{tasks} tasks`
	local tone = if (status.tasks_overdue or 0) > 0
		then "warn"
		elseif due > 0 then "accent"
		else "muted"
	return {
		{
			text = text,
			icon = "brain",
			tone = tone,
			command = "plugin.mneme.drill",
		},
	}
end)

tern.command({
	id = "drill",
	title = "Mneme: Drill due cards",
	icon = "brain",
	group = "Mneme",
	run = function(cx)
		open_mneme(cx, "drill")
	end,
})

tern.command({
	id = "decks",
	title = "Mneme: Browse decks",
	icon = "layers",
	group = "Mneme",
	run = function(cx)
		open_mneme(cx, "decks")
	end,
})

tern.command({
	id = "tasks",
	title = "Mneme: Open wiki tasks",
	icon = "list-checks",
	group = "Mneme",
	run = function(cx)
		open_mneme(cx, "tasks")
	end,
})

tern.command({
	id = "refresh",
	title = "Mneme: Refresh counts",
	icon = "repeat",
	group = "Mneme",
	run = function(cx)
		poll(cx)
	end,
})

poll(nil)
