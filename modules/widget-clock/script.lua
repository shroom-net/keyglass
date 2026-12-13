-- Responsive Clock Widget (`widget-clock`), digital or analog. The computer sets the keyboard's
-- system clock and zone; the display uses that same local clock with or without the computer.

local read_local_clock = clock and clock.local_time
local legacy_unix, legacy_offset, legacy_received

-- Old displays may cache their local zone at process start. Preserve the previous host-time
-- fallback if the widget is synced before the display/runtime update is installed.
local function apply_legacy_time(payload)
  local unix_sec = type(payload) == "table" and tonumber(payload.unix_sec)
  if unix_sec and unix_sec > 1000000000 then
    legacy_unix = math.floor(unix_sec)
    legacy_offset = math.floor(tonumber(payload.tz_offset_sec) or 0)
    legacy_received = os.time()
  end
end

function on_init()
  if not read_local_clock then apply_legacy_time(bus.get("host/time")) end
end

function on_event(topic, payload)
  if not read_local_clock and topic == "host/time" then apply_legacy_time(payload) end
end

local function current_local_time()
  local wall_time
  if read_local_clock then
    local unix_sec, offset = read_local_clock()
    wall_time = unix_sec + offset
  elseif legacy_unix then
    wall_time = legacy_unix + legacy_offset + math.max(0, os.time() - legacy_received)
  end
  if wall_time then return os.date("!*t", wall_time), wall_time, "!" end
  local now = os.time()
  return os.date("*t", now), now, ""
end

-- Analog face: a line-only clock that fills the tile's rectangle. Each tick sits where a ray
-- from the center at its angle meets the rounded rectangle, so the hands always point at
-- their marks. No numerals.
local function rect_edge(hw, hh, r, dx, dy)
  -- Distance from the center to the rounded rectangle along unit direction (dx, dy).
  local t = math.huge
  if math.abs(dx) > 1e-6 then t = math.min(t, hw / math.abs(dx)) end
  if math.abs(dy) > 1e-6 then t = math.min(t, hh / math.abs(dy)) end
  local px, py = dx * t, dy * t
  local kx, ky = hw - r, hh - r
  if r > 0 and math.abs(px) > kx and math.abs(py) > ky then
    -- In a corner: intersect with the corner circle instead.
    local ox, oy = (px > 0) and kx or -kx, (py > 0) and ky or -ky
    local b = dx * ox + dy * oy
    local c = ox * ox + oy * oy - r * r
    t = b + math.sqrt(math.max(0, b * b - c))
  end
  return t
end

local function draw_hand(ctx, cx, cy, dx, dy, back, len, width, color)
  local x1, y1 = cx - dx * back, cy - dy * back
  local x2, y2 = cx + dx * len, cy + dy * len
  ctx:line(x1, y1, x2, y2, width, color)
  -- Round the caps.
  ctx:circle(x1, y1, width * 0.5, color)
  ctx:circle(x2, y2, width * 0.5, color)
end

local function draw_analog(ctx, tx, ty, tw, th, now)
  -- Keep clear of the bottom bezel lip, same as the digital layouts.
  local pad = math.max(10, math.min(tw, th) * 0.07)
  local fx, fy = tx + pad, ty + pad
  local fw, fh = tw - pad * 2, th * 0.86 - pad * 2
  local cx, cy = fx + fw * 0.5, fy + fh * 0.5
  -- On a double-wide tile, keep the 1-slot proportions so the marks don't spread too thin.
  fw = math.min(fw, fh * 2.1)
  local hw, hh = fw * 0.5, fh * 0.5
  local radius = math.min(hw, hh) * 0.28

  local tick_minor = { 1.0, 1.0, 1.0, 0.28 }
  local tick_hour = { 1.0, 1.0, 1.0, 0.85 }
  local hand = { 1.0, 1.0, 1.0, 0.96 }
  local accent = { 1.0, 0.48, 0.27, 1.0 }

  local scale = math.min(1.0, math.min(hw, hh) / 95)
  for i = 0, 59 do
    local a = math.rad(i * 6)
    local dx, dy = math.sin(a), -math.cos(a)
    local d = rect_edge(hw, hh, radius, dx, dy)
    local is_hour = i % 5 == 0
    local is_quarter = i % 15 == 0
    local len = (is_quarter and 18 or (is_hour and 12 or 5)) * scale
    local width = is_hour and 2.2 or 1.2
    ctx:line(cx + dx * (d - len), cy + dy * (d - len), cx + dx * d, cy + dy * d, width,
      is_hour and tick_hour or tick_minor)
  end

  local sec = now.sec
  local min = now.min + sec / 60
  local hour = (now.hour % 12) + min / 60

  local ha = math.rad(hour * 30)
  local hdx, hdy = math.sin(ha), -math.cos(ha)
  local hd = rect_edge(hw, hh, radius, hdx, hdy)
  draw_hand(ctx, cx, cy, hdx, hdy, 0, math.min(hd * 0.55, hh * 0.95), 5.0 * scale + 1, hand)

  local ma = math.rad(min * 6)
  local mdx, mdy = math.sin(ma), -math.cos(ma)
  local md = rect_edge(hw, hh, radius, mdx, mdy)
  draw_hand(ctx, cx, cy, mdx, mdy, 0, md - 24 * scale, 3.0 * scale + 0.6, hand)

  local sa = math.rad(sec * 6)
  local sdx, sdy = math.sin(sa), -math.cos(sa)
  local sd = rect_edge(hw, hh, radius, sdx, sdy)
  draw_hand(ctx, cx, cy, sdx, sdy, 14 * scale, sd - 8 * scale, 1.4, accent)

  ctx:circle(cx, cy, 5.0 * scale + 1, accent)
  ctx:circle(cx, cy, 1.8, { 0.05, 0.06, 0.08, 1.0 })
end

function on_render(ctx, stage)
  if stage ~= "tile" then return end
  local sr = module.slot_rect()
  if not sr then return end

  local tx, ty, tw, th = sr.x, sr.y, sr.w, sr.h
  local use_24h = module.config().use_24h == true
  local now, ts, date_prefix = current_local_time()
  local white = { 1.0, 1.0, 1.0, 0.98 }
  local subtle = { 0.74, 0.80, 0.88, 0.78 }
  local cx = tx + tw * 0.5

  ctx:clip(tx, ty, tw, th)

  if module.config().style == "analog" then
    draw_analog(ctx, tx, ty, tw, th, now)
  elseif tw < 260 then
    -- Half-slot compact layout (kept cleanly above the bottom bezel shadow)
    local h_val = use_24h and now.hour or ((now.hour % 12 == 0) and 12 or (now.hour % 12))
    local time_s = use_24h and string.format("%02d:%02d", h_val, now.min) or string.format("%d:%02d", h_val, now.min)
    ctx:text(cx, ty + 20, time_s, 46, white, "center")
    local day_s = string.upper(os.date(date_prefix .. "%a %d", ts))
    local sub = use_24h and day_s or (day_s .. "  " .. (now.hour >= 12 and "PM" or "AM"))
    ctx:text(cx, ty + 84, sub, 15, subtle, "center")
  elseif tw > 580 then
    -- Widescreen 2-slot layout: large time + live seconds on left, full weekday + date on right
    local h_val = use_24h and now.hour or ((now.hour % 12 == 0) and 12 or (now.hour % 12))
    local time_s = use_24h and string.format("%02d:%02d", h_val, now.min) or string.format("%d:%02d", h_val, now.min)
    local sec_s = string.format(":%02d", now.sec)
    local left_x = tx + tw * 0.34
    ctx:text(left_x, ty + 24, time_s, 80, white, "center")
    ctx:text(left_x + (#time_s >= 5 and 114 or 94), ty + 58, sec_s, 28, subtle, "left")
    if not use_24h then
      ctx:text(left_x + (#time_s >= 5 and 114 or 94), ty + 26, (now.hour >= 12) and "PM" or "AM", 22, subtle, "left")
    end
    ctx:rect(tx + tw * 0.60, ty + 18, 1.0, th - 54, { 1, 1, 1, 0.14 })
    local rx = tx + tw * 0.64
    ctx:text(rx, ty + 30, string.upper(os.date(date_prefix .. "%A", ts)), 26, white, "left")
    ctx:text(rx, ty + 68, string.upper(os.date(date_prefix .. "%B %d, %Y", ts)), 18, subtle, "left")
  else
    -- Classic 1-slot layout: lifted cleanly out of the bottom 15% bezel lip so date stays
    -- crisp whether sitting upright or slouching!
    local y_time = ty + 24
    if use_24h then
      local time_s = string.format("%02d:%02d", now.hour, now.min)
      ctx:text(cx, y_time, time_s, 72, white, "center")
    else
      local h12 = now.hour % 12
      if h12 == 0 then h12 = 12 end
      local time_s = string.format("%d:%02d", h12, now.min)
      local ampm = (now.hour >= 12) and "PM" or "AM"
      local shift = (#time_s >= 5) and 22 or 18
      ctx:text(cx - shift, y_time, time_s, 72, white, "center")
      local ampm_x = cx + (#time_s >= 5 and 76 or 58)
      ctx:text(ampm_x, y_time + 40, ampm, 24, subtle, "left")
    end
    local date_s = string.upper(os.date(date_prefix .. "%A, %b %d, %Y", ts))
    ctx:text(cx, ty + 114, date_s, 15, subtle, "center")
  end

  ctx:clear_clip()
end
