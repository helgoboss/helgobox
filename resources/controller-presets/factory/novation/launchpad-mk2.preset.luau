--- name: Launchpad mk2 - Session mode (Experimental)
--- realearn_version: 2.16.0-pre.8
--- author: helgoboss
--- device_manufacturer: Novation
--- device_name: Launchpad mk2
--- description: |
---     This controller preset exposes all control elements of the Launchpad mk2 in a neutral way. It supports
---     ReaLearn color feedback as well as Playtime slot status feedback.
--- midi_identity_pattern: F0 7E ? 06 02 00 20 29 69 00 00 00 * F7
--- provided_schemes: [novation/launchpad-mk2/session, grid]

--!strict

-- Requires

local preset_runtime = require("preset_runtime")
local realearn = require("realearn")

-- Define MIDI scripts

local common_lua = preset_runtime.include_str("novation/launchpad-lib/compartment-common.luau")

local function build_pad_script(pad_index: number): string
	return `return require("compartment").pad_script({pad_index}, y, context)`
end

-- Single buttons

local function simple_button(id: string, name: string, cc: number): realearn.Mapping
	return realearn.Mapping {
		id = id,
		name = name,
		source = realearn.Source.MidiControlChangeValue {
			channel = 0,
			controller_number = cc,
			character = "Button",
		},
		target = realearn.Target.Virtual {
			id = id,
			character = "Button",
		},
	}
end

local init_mapping = realearn.Mapping {
	name = "Select session layout",
	source = realearn.Source.MidiScript {
		script_kind = "Lua",
		script = [[
local session_layout = 0x00
local select_session_layout = { 0xF0, 0x00, 0x20, 0x29, 0x02, 0x18, 0x22, session_layout, 0xF7 }

local messages = {}
if y ~= nil then
    table.insert(messages, select_session_layout)
end

return {
    messages = messages
}
        ]]
	},
	target = realearn.Target.Dummy {
	}
}

local mappings = {
	init_mapping,

	simple_button("cursor-up", "Up", 104),
	simple_button("cursor-down", "Down", 105),
	simple_button("cursor-left", "Left", 106),
	simple_button("cursor-right", "Right", 107),
	simple_button("session", "Session", 108),
	simple_button("user-1", "User 1", 109),
	simple_button("user-2", "User 2", 110),
	simple_button("mixer", "Mixer", 111),
}

-- Clip launch buttons

for col = 0, 7 do
	local human_col = col + 1
	for row = 0, 7 do
		local human_row = row + 1
		local key_number_offset = 11 + (7 - row) * 10
		local id = `col{human_col}/row{human_row}/pad`
		local control_mapping = realearn.Mapping {
			id = id,
			feedback_enabled = false,
			source = realearn.Source.MidiNoteVelocity {
				channel = 0,
				key_number = key_number_offset + col,
			},
			target = realearn.Target.Virtual {
				id = id,
				character = "Button",
			},
		}
		local feedback_mapping = realearn.Mapping {
			id = `{id}-feedback`,
			control_enabled = false,
			source = realearn.Source.MidiScript {
				script_kind = "Lua",
				script = build_pad_script(key_number_offset + col),
			},
			target = realearn.Target.Virtual {
				id = id,
				character = "Button",
			},
		}
		table.insert(mappings, control_mapping)
		table.insert(mappings, feedback_mapping)
	end
end

-- Scene launch buttons

for row = 0, 7 do
	local human_row = row + 1
	local id = `row{human_row}/play`
	local mapping = realearn.Mapping {
		id = id,
		source = realearn.Source.MidiNoteVelocity {
			channel = 0,
			key_number = 19 + (7 - row) * 10,
		},
		target = realearn.Target.Virtual {
			id = id,
			character = "Button",
		},
	}
	table.insert(mappings, mapping)
end

return realearn.Compartment {
	common_lua = common_lua,
	mappings = mappings,
	custom_data = {
		grid = {
			column_count = 8,
			row_count = 8,
		},
	}
}