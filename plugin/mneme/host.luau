-- Host half: polls `mneme status --json` on the session daemon's machine and
-- exposes a widget to every window attached to this host.

local status: {
	cards_due: number?,
	cards_total: number?,
	reviewed_today: number?,
	tasks_open: number?,
	tasks_next: number?,
	tasks_overdue: number?,
}? = nil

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

tern.chrome.widget("due", {
	name = "Mneme",
	description = "Due spaced-repetition cards and open wiki tasks",
	icon = "brain",
	styles = { "text", "ring" },
	render = function()
		if status == nil then
			return nil
		end
		local due = status.cards_due or 0
		local tasks = status.tasks_open or 0
		local overdue = status.tasks_overdue or 0
		local total = status.cards_total or 0
		local done_today = status.reviewed_today or 0

		local text: string
		if due > 0 and tasks > 0 then
			text = `{due} due · {tasks} tasks`
		elseif due > 0 then
			text = `{due} due`
		elseif tasks > 0 then
			text = `{tasks} tasks`
		else
			text = "Caught up"
		end

		local tone: string? = nil
		if overdue > 0 then
			tone = "warn"
		elseif due > 0 then
			tone = "accent"
		else
			tone = "ok"
		end

		local value = 1.0
		if total > 0 then
			value = math.max(0.0, math.min(1.0, (total - due) / total))
		end

		return {
			text = text,
			tone = tone,
			value = value,
			title = `Due cards: {due}\nReviewed today: {done_today}\nOpen tasks: {tasks} ({overdue} overdue)`,
			command = "plugin.mneme.drill",
		}
	end,
})

local function poll()
	tern.process.run({ mneme_bin(), "status", "--json" }, { timeout_ms = 5000 }, function(result)
		if result.status == 0 then
			local ok, decoded = pcall(tern.json.decode, result.stdout)
			if ok and type(decoded) == "table" then
				status = decoded
				tern.chrome.refresh()
			end
		end
		tern.timer(30000, poll)
	end)
end

poll()
