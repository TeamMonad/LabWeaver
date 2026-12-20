#!/usr/bin/env python3
"""Generate the same-formula synthetic 365-day sensor CSV as E/tools/demo_research.py.

Formula copied from demo_research.synthetic_rows (2025-01-01..2025-12-31):
temperature has a triangular mid-year peak plus weekly wobble; humidity and
CO2 drift upward linearly with small periodic terms. All data is synthetic.
"""
import csv
import datetime
from decimal import Decimal
from pathlib import Path

OUT = Path(__file__).resolve().parent / "sensor_readings_365.csv"


def fmt_hundredths(value):
    return "%d.%02d" % (value // 100, value % 100)


def synthetic_rows():
    start = datetime.date(2025, 1, 1)
    rows = []
    for day in range(365):
        date_value = start + datetime.timedelta(days=day)
        peak = day if day <= 182 else 364 - day
        temp_h = 1000 + (peak * 600) // 182 + ((day % 7) - 3) * 35
        humidity = 55 + (day * 18) // 364 - 9 + ((day % 5) - 2)
        co2 = 420 + (day * 40) // 364 + ((day % 7) - 3) * 3 + (day % 5)
        rows.append((date_value.isoformat(), Decimal(fmt_hundredths(temp_h)),
                     Decimal(str(humidity)), Decimal(str(co2))))
    return rows


def main():
    rows = synthetic_rows()
    with OUT.open("w", encoding="utf-8", newline="") as stream:
        writer = csv.writer(stream, lineterminator="\n")
        writer.writerow(["date", "temp_c", "humidity_pct", "co2_ppm"])
        for day, temp, humidity, co2 in rows:
            writer.writerow([day, format(temp, "f"), format(humidity, "f"), format(co2, "f")])
    print("wrote %d rows -> %s" % (len(rows), OUT))


if __name__ == "__main__":
    main()
