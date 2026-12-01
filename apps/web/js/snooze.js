// Parse snooze phrases against the device's local calendar and clock.
const weekdays = ["sunday", "monday", "tuesday", "wednesday", "thursday", "friday", "saturday"];
const months = ["january", "february", "march", "april", "may", "june", "july", "august", "september", "october", "november", "december"];
const units = ["zero", "one", "two", "three", "four", "five", "six", "seven", "eight", "nine", "ten", "eleven", "twelve", "thirteen", "fourteen", "fifteen", "sixteen", "seventeen", "eighteen", "nineteen"];
const tens = ["", "", "twenty", "thirty", "forty", "fifty", "sixty", "seventy", "eighty", "ninety"];

function indexOfName(names, word) {
  return names.findIndex(name => name === word || name.slice(0, 3) === word);
}

function quantity(text) {
  if (/^\d+$/.test(text)) return Number(text);
  if (["a", "an"].includes(text)) return 1;
  if (text === "half an" || text === "half a") return 0.5;
  const small = units.indexOf(text);
  if (small >= 0) return small;
  const [first, last, extra] = text.split(/[ -]/);
  const decimal = tens.indexOf(first);
  const digit = last === undefined ? 0 : units.indexOf(last);
  return !extra && decimal > 1 && digit >= 0 && digit < 10 ? decimal * 10 + digit : NaN;
}

function relative(text, now) {
  let rest = text.replace(/^in /, "").replace(/ (?:later|from now)$/, "");
  let days = 0;
  let minutes = 0;
  while (rest) {
    const part = rest.match(/^([a-z0-9 -]+?)\s*(minutes?|mins?|m|hours?|hrs?|h|days?|d|weeks?|w)\b/);
    if (!part) return NaN;
    const count = quantity(part[1].trim());
    if (!Number.isFinite(count) || count < 0 || count > 100000) return NaN;
    const unit = part[2][0];
    if (unit === "w" || unit === "d") {
      const offset = unit === "w" ? count * 7 : count;
      days += Math.floor(offset);
      minutes += (offset % 1) * 1440;
    } else {
      minutes += count * (unit === "h" ? 60 : 1);
    }
    rest = rest.slice(part[0].length);
    if (rest && !/^ (?:and )?\S/.test(rest)) return NaN;
    rest = rest.replace(/^ (?:and )?/, "");
  }
  const date = new Date(now);
  date.setDate(date.getDate() + days);
  return date.getTime() + minutes * 60000;
}

function clock(text, now) {
  if (!text || text === "same time" || text === "the same time") return [now.getHours(), now.getMinutes()];
  if (text === "noon" || text === "midday") return [12, 0];
  if (text === "midnight") return [0, 0];
  const m = text.match(/^(\d{1,2})(?::(\d{2}))?\s*(am|pm)?$/);
  if (!m) return null;
  let hour = Number(m[1]);
  const minute = Number(m[2] || 0);
  if (minute > 59 || (m[3] ? hour < 1 || hour > 12 : hour > 23)) return null;
  if (m[3]) hour = hour % 12 + (m[3] === "pm" ? 12 : 0);
  return [hour, minute];
}

function onDate(year, month, day, hour, minute) {
  if (year < 1000 || year > 9999) return NaN;
  const date = new Date(year, month, day, hour, minute);
  // Reject invalid calendar dates and local times skipped by a DST transition.
  return date.getMonth() === month && date.getDate() === day &&
    date.getHours() === hour && date.getMinutes() === minute ? date.getTime() : NaN;
}

export function parseSnoozeTime(value, nowMillis) {
  const now = new Date(nowMillis);
  const text = value.trim().toLowerCase().replace(/\b([ap])\.\s*m\.?\b\.?/g, "$1m").replace(/,/g, " ").replace(/\s+/g, " ");
  if (!text) return NaN;
  const duration = relative(text, now);
  if (Number.isFinite(duration)) return duration;

  const match = text.match(/^(.*?)(?: (?:at )?(the same time|same time|noon|midday|midnight|\d{1,2}:\d{2}(?:\s*[ap]m)?|\d{1,2}\s*[ap]m)| at (\d{1,2}))$/);
  let dateText = match ? match[1] : text;
  let timeText = match?.[2] ?? match?.[3];
  const iso = text.match(/^(\d{4})-(\d{2})-(\d{2})(?:[t ](\d{1,2}:\d{2}))?$/);
  if (iso) {
    const time = clock(iso[4], now);
    return time ? onDate(Number(iso[1]), Number(iso[2]) - 1, Number(iso[3]), ...time) : NaN;
  }

  const standalone = !match && clock(text, now);
  if (standalone) {
    dateText = "today";
    timeText = text;
  }
  const time = clock(timeText, now);
  if (!time) return NaN;
  const dayOffset = {today: 0, tomorrow: 1, "the day after tomorrow": 2, "next week": 7}[dateText];
  const weekday = dateText.match(/^(?:(next|this) )?([a-z]+)$/);
  const dayIndex = weekday ? indexOfName(weekdays, weekday[2]) : -1;
  if (Number.isInteger(dayOffset) || dayIndex >= 0) {
    let offset = dayOffset ?? (dayIndex - now.getDay() + 7) % 7;
    const elapsedToday = offset === 0 && onDate(now.getFullYear(), now.getMonth(), now.getDate(), ...time) <= nowMillis;
    if (offset === 0 && dayIndex >= 0 && (weekday[1] === "next" || !weekday[1] && elapsedToday)) offset = 7;
    if (standalone && elapsedToday) offset = 1;
    const target = new Date(now.getFullYear(), now.getMonth(), now.getDate() + offset, 12);
    return onDate(target.getFullYear(), target.getMonth(), target.getDate(), ...time);
  }

  const dayFirst = dateText.match(/^(?:([a-z]+) )?(?:the )?(\d{1,2})(?:st|nd|rd|th)? (?:of )?([a-z]+)\.?(?: (\d{4}))?$/);
  const monthFirst = dateText.match(/^(?:([a-z]+) )?([a-z]+)\.? (?:the )?(\d{1,2})(?:st|nd|rd|th)?(?: (\d{4}))?$/);
  if (!dayFirst && !monthFirst) return NaN;
  const [, weekdayName, first, second, explicitYear] = dayFirst ?? monthFirst;
  const day = Number(dayFirst ? first : second);
  const month = indexOfName(months, dayFirst ? second : first);
  const requiredWeekday = weekdayName ? indexOfName(weekdays, weekdayName) : -1;
  if (day < 1 || month < 0 || (weekdayName && requiredWeekday < 0)) return NaN;
  const firstYear = explicitYear ? Number(explicitYear) : now.getFullYear();
  for (let year = firstYear; year <= firstYear + (explicitYear ? 0 : 28); year++) {
    const stamp = onDate(year, month, day, ...time);
    if (Number.isFinite(stamp) && (explicitYear || stamp > nowMillis) &&
        (requiredWeekday < 0 || new Date(stamp).getDay() === requiredWeekday)) return stamp;
  }
  return NaN;
}
