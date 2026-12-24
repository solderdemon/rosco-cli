-- Runs inside the emulator and passes the cards' video, sound and pins to the
-- panel over a socket. See src/panel.rs for the other end.
--
-- To the panel:   type byte, little-endian u32 length, payload
--   H  key=value lines about the machine, once
--   V  u16 width, u16 height, then 32-bit pixels; only when the picture changes
--   A  signed 16-bit stereo samples
--   S  signed 16-bit samples of the PSG's channels A, B and C, at about half
--      the sample rate
--   G  32 pin levels then 4 port directions, as 0 and 1; only on a change
--   T  emulation speed in percent, once a second
-- From the panel, one a line:
--   P<pin> <0|1>          1 holds the pin's button to ground
--   K<code> <0|1>         a key of the PS/2 keyboard by its scan code in set 2,
--                         plus 0x100 for those that send 0xE0 first
--   M<dx> <dy> <buttons>  movement and buttons of the PS/2 mouse

local machine = manager.machine

local link = emu.file("", "rw")
local failed = link:open("socket.@ADDRESS@")
if failed then
	emu.print_error("panel: could not connect: " .. tostring(failed))
	return
end

local function send(kind, payload)
	link:write(string.pack("<c1I4", kind, #payload) .. payload)
end

local function find(pattern)
	for tag, device in pairs(machine.devices) do
		if tag:match(pattern) then return device, tag end
	end
end

local gpio, gpio_tag = find("^:bus%d:gpio$")
local _, video_tag = find("^:bus%d:video$")
local _, audio_tag = find("^:bus%d:ym2149$")
local screen = video_tag and machine.screens[video_tag .. ":screen"]

send("H", string.format("sample_rate=%d\n", machine.samplerate))

-- Pins

local pins, dirs, buttons = {}, {}, {}
if gpio then
	for i = 0, 31 do pins[i + 1] = gpio:output("gpio_pin" .. i) end
	for i = 0, 3 do dirs[i + 1] = gpio:output("gpio_dir" .. i) end
	for port = 0, 3 do
		for _, field in pairs(machine.ioport.ports[gpio_tag .. ":PORT." .. port].fields) do
			for bit = 0, 7 do
				if field.mask == 1 << bit then buttons[port * 8 + bit] = field end
			end
		end
	end
end

local last_pins
local function send_pins()
	local levels = {}
	for i = 1, 32 do levels[i] = pins[i]:get() end
	for i = 1, 4 do levels[32 + i] = dirs[i]:get() end
	local now = table.concat(levels)
	if now ~= last_pins then
		last_pins = now
		send("G", now)
	end
end

-- Keyboard and mouse. Inputs are looked at once a frame, so a second change
-- of the same kind has to wait for the next one or it would be lost.

local ps2_tag = select(2, find("^:bus%d:gpio:j%d:ps2$"))
local keys, moves = {}, {}
local mouse_x, mouse_y, mouse_buttons = 0, 0, 0

local function ps2_input(port, mask)
	for _, field in pairs(machine.ioport.ports[ps2_tag .. ":" .. port].fields) do
		if field.mask == mask then return field end
	end
end

local function press_key()
	local key = table.remove(keys, 1)
	if not key then return end
	local port = (key.code > 0xff and "kbd:EXT" or "kbd:KEY") .. (key.code >> 4 & 15)
	if machine.ioport.ports[ps2_tag .. ":" .. port] then
		local field = ps2_input(port, 1 << (key.code & 15))
		if field then field:set_value(key.down) end
	end
end

local function move_mouse()
	while moves[1] do
		local move = table.remove(moves, 1)
		mouse_x = (mouse_x + move.x) & 0xffff
		mouse_y = (mouse_y + move.y) & 0xffff
		ps2_input("mouse:X", 0xffff):set_value(mouse_x)
		ps2_input("mouse:Y", 0xffff):set_value(mouse_y)
		if move.buttons ~= mouse_buttons then
			mouse_buttons = move.buttons
			for bit = 0, 2 do
				ps2_input("mouse:BUTTONS", 1 << bit):set_value(mouse_buttons >> bit & 1)
			end
			return
		end
	end
end

local received = ""
local function take_commands()
	local data = link:read(4096)
	if not data or #data == 0 then return end
	received = received .. data
	while true do
		local line, rest = received:match("^([^\n]*)\n(.*)$")
		if not line then break end
		received = rest
		local pin, state = line:match("^P(%d+) ([01])$")
		local button = pin and buttons[tonumber(pin)]
		if button then button:set_value(tonumber(state)) end
		if ps2_tag then
			local code, down = line:match("^K(%d+) ([01])$")
			if code then keys[#keys + 1] = { code = tonumber(code), down = tonumber(down) } end
			local x, y, held = line:match("^M(-?%d+) (-?%d+) ([0-7])$")
			if x then moves[#moves + 1] = { x = tonumber(x), y = tonumber(y), buttons = tonumber(held) } end
		end
	end
end

-- Picture

local last_picture
local function send_picture()
	local pixels, width, height = screen:pixels()
	if pixels ~= last_picture then
		last_picture = pixels
		send("V", string.pack("<I2I2", width, height) .. pixels)
	end
end

-- Sound

local speaker_tag = audio_tag and audio_tag .. ":speaker"
local psg_tag = audio_tag and audio_tag .. ":psg"

local function interleave(channels, step)
	local out, n, count = {}, 0, #channels
	local pack, format = string.pack, "<" .. ("i2"):rep(count)
	local a, b, c = channels[1], channels[2], channels[3]
	local function sample(value)
		value = value * 32767
		if value > 32767 then return 32767 elseif value < -32768 then return -32768 end
		return value // 1 | 0
	end
	for i = 1, #a, step do
		n = n + 1
		if c then
			out[n] = pack(format, sample(a[i]), sample(b[i]), sample(c[i]))
		else
			out[n] = pack(format, sample(a[i]), sample(b[i]))
		end
	end
	return table.concat(out)
end

if audio_tag then
	machine.sounds[speaker_tag].hook = true
	machine.sounds[psg_tag].hook = true
	emu.register_sound_update(function(sounds)
		local speaker, psg = sounds[speaker_tag], sounds[psg_tag]
		if speaker and #speaker == 2 then send("A", interleave(speaker, 1)) end
		if psg and #psg == 3 and speaker then
			-- The PSG makes samples at its own rate, several times the machine's
			local step = math.max(1, math.floor(2 * #psg[1] / math.max(1, #speaker[1]) + 0.5))
			send("S", interleave(psg, step))
		end
	end)
end

-- Globals, or the subscriptions would be collected and the updates stop

local frames = 0
rosco_panel_frames = emu.add_machine_frame_notifier(function()
	if gpio then
		take_commands()
		if ps2_tag then
			press_key()
			move_mouse()
		end
		send_pins()
	end
	if screen then send_picture() end
	frames = frames + 1
	if frames % 60 == 0 then
		send("T", string.format("%.0f", machine.video.speed_percent * 100))
	end
end)
