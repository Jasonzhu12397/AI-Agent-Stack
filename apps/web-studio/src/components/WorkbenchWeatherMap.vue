<script setup lang="ts">
import { computed, onMounted, ref } from "vue";
import { t } from "../i18n";
import {
  getWorkbenchPlace,
  getWorkbenchWeather,
  type WorkbenchPlace,
  type WorkbenchWeather,
} from "../services/api";

const WEATHER_PLACE_KEY = "nova.workbench.weather.place";
const MAP_QUERY_KEY = "nova.workbench.map.query";

const weatherPlace = ref("");
const weather = ref<WorkbenchWeather | null>(null);
const weatherLoading = ref(false);
const weatherError = ref("");
const mapQuery = ref("");
const mapPlace = ref<WorkbenchPlace | null>(null);
const mapLoading = ref(false);
const mapError = ref("");

function savedValue(key: string, fallback: string): string {
  try {
    const stored = localStorage.getItem(key);
    if (stored && stored.trim()) return stored;
  } catch {
    // Private browsing can deny storage; the widget still works this session.
  }
  return fallback;
}

async function refreshWeather(): Promise<void> {
  const place = weatherPlace.value.trim() || t("Xi'an");
  weatherLoading.value = true;
  weatherError.value = "";
  try {
    weather.value = await getWorkbenchWeather(place);
    weatherPlace.value = place;
    try {
      localStorage.setItem(WEATHER_PLACE_KEY, place);
    } catch {
      // Ignore storage failures.
    }
  } catch (cause) {
    weatherError.value = cause instanceof Error ? cause.message : t("Weather lookup failed");
  } finally {
    weatherLoading.value = false;
  }
}

async function searchPlace(): Promise<void> {
  const query = mapQuery.value.trim() || t("Xi'an Bell Tower");
  mapLoading.value = true;
  mapError.value = "";
  try {
    const result = await getWorkbenchPlace(query, weatherPlace.value.trim());
    mapPlace.value = result.place;
    mapQuery.value = query;
    if (!result.place) mapError.value = t("No matching place found");
    try {
      localStorage.setItem(MAP_QUERY_KEY, query);
    } catch {
      // Ignore storage failures.
    }
  } catch (cause) {
    mapError.value = cause instanceof Error ? cause.message : t("Place lookup failed");
  } finally {
    mapLoading.value = false;
  }
}

const mapImageUrl = computed(() => {
  const place = mapPlace.value;
  if (!place || place.latitude === null || place.longitude === null) return "";
  return (
    "/api/v1/workbench/static-map/?longitude=" +
    encodeURIComponent(String(place.longitude)) +
    "&latitude=" +
    encodeURIComponent(String(place.latitude)) +
    "&zoom=16"
  );
});

const weatherHeadline = computed(() => {
  const value = weather.value?.current.temperature_c;
  return value === undefined ? "—" : Math.round(value) + "°C";
});

onMounted(() => {
  weatherPlace.value = savedValue(WEATHER_PLACE_KEY, t("Xi'an"));
  mapQuery.value = savedValue(MAP_QUERY_KEY, t("Xi'an Bell Tower"));
  void refreshWeather();
  void searchPlace();
});
</script>

<template>
  <section class="workbench-atmosphere">
    <article class="atmosphere-card weather-card">
      <header class="atmosphere-head">
        <div>
          <span class="atmosphere-eyebrow">{{ t("Live environment") }}</span>
          <h2>{{ t("Current weather") }}</h2>
        </div>
        <div class="atmosphere-actions">
          <el-input
            v-model="weatherPlace"
            class="atmosphere-input"
            :placeholder="t('City or place')"
            @keyup.enter="refreshWeather"
          />
          <el-button :loading="weatherLoading" @click="refreshWeather">{{ t("Refresh") }}</el-button>
        </div>
      </header>

      <el-alert v-if="weatherError" :title="weatherError" type="error" :closable="false" show-icon />

      <div v-if="weather" class="weather-body">
        <div class="weather-now">
          <div class="weather-temperature">{{ weatherHeadline }}</div>
          <div class="weather-copy">
            <strong>{{ weather.current.description || t("Weather") }}</strong>
            <span>{{ weather.place.name }}<template v-if="weather.place.admin1"> · {{ weather.place.admin1 }}</template></span>
            <small v-if="weather.current.observed_at">{{ t("Observed") }} {{ weather.current.observed_at }}</small>
          </div>
        </div>
        <div class="weather-facts">
          <div>
            <span>{{ t("Feels like") }}</span>
            <strong>{{ weather.current.apparent_temperature_c ?? "—" }}°C</strong>
          </div>
          <div>
            <span>{{ t("Humidity") }}</span>
            <strong>{{ weather.current.humidity_percent ?? "—" }}%</strong>
          </div>
          <div>
            <span>{{ t("Wind") }}</span>
            <strong>{{ weather.current.wind_kmh ?? "—" }} km/h</strong>
          </div>
        </div>
        <div class="weather-days">
          <div v-for="day in weather.days" :key="day.date" class="weather-day">
            <span>{{ day.date }}</span>
            <strong>{{ day.temperature_min_c ?? "—" }}° / {{ day.temperature_max_c ?? "—" }}°</strong>
            <small>{{ day.description || t("Forecast") }}</small>
          </div>
        </div>
      </div>
      <p v-else-if="!weatherLoading && !weatherError" class="atmosphere-empty">{{ t("No weather data yet") }}</p>
    </article>

    <article class="atmosphere-card map-card">
      <header class="atmosphere-head">
        <div>
          <span class="atmosphere-eyebrow">{{ t("Amap place search") }}</span>
          <h2>{{ t("Map") }}</h2>
        </div>
        <div class="atmosphere-actions">
          <el-input
            v-model="mapQuery"
            class="atmosphere-input"
            :placeholder="t('Search a place')"
            @keyup.enter="searchPlace"
          />
          <el-button :loading="mapLoading" @click="searchPlace">{{ t("Search") }}</el-button>
        </div>
      </header>

      <el-alert v-if="mapError" :title="mapError" type="error" :closable="false" show-icon />

      <div v-if="mapImageUrl" class="map-frame">
        <img :src="mapImageUrl" :alt="t('Place map')" loading="lazy" />
      </div>
      <div v-else class="map-placeholder">
        <span class="map-pin">◎</span>
        <p>{{ mapLoading ? t("Loading map") : t("Search a place to show it on the map") }}</p>
      </div>

      <footer v-if="mapPlace" class="map-caption">
        <div>
          <strong>{{ mapPlace.name }}</strong>
          <span>{{ mapPlace.address || mapPlace.city || mapPlace.admin1 }}</span>
        </div>
        <small>{{ mapPlace.longitude }}, {{ mapPlace.latitude }}</small>
      </footer>
    </article>
  </section>
</template>

<style scoped>
.workbench-atmosphere {
  display: grid;
  grid-template-columns: minmax(0, 1fr) minmax(0, 1fr);
  gap: 14px;
  margin-top: 14px;
}
.atmosphere-card {
  display: flex;
  min-width: 0;
  flex-direction: column;
  gap: 12px;
  padding: 18px 20px 16px;
  background: #fff;
  border: 1px solid #dbe7e1;
  border-radius: 14px;
}
.atmosphere-head {
  display: flex;
  align-items: flex-start;
  justify-content: space-between;
  gap: 12px;
  flex-wrap: wrap;
}
.atmosphere-eyebrow {
  color: #6c857a;
  font-size: 11px;
  font-weight: 600;
  letter-spacing: 0.14em;
  text-transform: uppercase;
}
.atmosphere-head h2 {
  margin: 4px 0 0;
  color: #10231b;
  font-size: 20px;
  font-weight: 600;
}
.atmosphere-actions {
  display: flex;
  gap: 8px;
  align-items: center;
}
.atmosphere-input {
  width: 168px;
}
.weather-body {
  display: flex;
  flex-direction: column;
  gap: 14px;
}
.weather-now {
  display: flex;
  align-items: center;
  gap: 16px;
}
.weather-temperature {
  color: #0a7f58;
  font-size: 46px;
  font-weight: 600;
  line-height: 1;
  letter-spacing: -0.04em;
}
.weather-copy {
  display: flex;
  flex-direction: column;
  gap: 4px;
  min-width: 0;
}
.weather-copy strong {
  color: #173c2d;
  font-size: 15px;
}
.weather-copy span,
.weather-copy small {
  color: #677d72;
  font-size: 12px;
}
.weather-facts {
  display: grid;
  grid-template-columns: repeat(3, minmax(0, 1fr));
  gap: 10px;
  padding: 12px 0;
  border-top: 1px solid #edf3ef;
  border-bottom: 1px solid #edf3ef;
}
.weather-facts div {
  display: flex;
  flex-direction: column;
  gap: 4px;
}
.weather-facts span {
  color: #71857a;
  font-size: 11px;
}
.weather-facts strong {
  color: #173c2d;
  font-size: 14px;
}
.weather-days {
  display: grid;
  grid-template-columns: repeat(auto-fit, minmax(92px, 1fr));
  gap: 8px;
}
.weather-day {
  display: flex;
  flex-direction: column;
  gap: 3px;
  padding: 9px 10px;
  background: #f6faf8;
  border-radius: 9px;
}
.weather-day span {
  color: #6c857a;
  font-size: 11px;
}
.weather-day strong {
  color: #173c2d;
  font-size: 13px;
}
.weather-day small {
  color: #71857a;
  font-size: 11px;
  white-space: nowrap;
  overflow: hidden;
  text-overflow: ellipsis;
}
.map-frame {
  position: relative;
  overflow: hidden;
  border: 1px solid #dbe7e1;
  border-radius: 10px;
  aspect-ratio: 16 / 9;
  background: #f6faf8;
}
.map-frame img {
  display: block;
  width: 100%;
  height: 100%;
  object-fit: cover;
}
.map-placeholder {
  display: flex;
  flex-direction: column;
  align-items: center;
  justify-content: center;
  gap: 6px;
  aspect-ratio: 16 / 9;
  color: #71857a;
  background: linear-gradient(135deg, #f6faf8, #edf6f1);
  border: 1px dashed #cfe3d8;
  border-radius: 10px;
}
.map-pin {
  color: #0a7f58;
  font-size: 30px;
}
.map-caption {
  display: flex;
  align-items: flex-start;
  justify-content: space-between;
  gap: 12px;
}
.map-caption div {
  display: flex;
  min-width: 0;
  flex-direction: column;
  gap: 3px;
}
.map-caption strong {
  color: #173c2d;
  font-size: 13px;
}
.map-caption span,
.map-caption small {
  color: #71857a;
  font-size: 11px;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}
.atmosphere-empty {
  color: #71857a;
  font-size: 13px;
}
@media (max-width: 900px) {
  .workbench-atmosphere {
    grid-template-columns: minmax(0, 1fr);
  }
  .atmosphere-actions {
    width: 100%;
  }
  .atmosphere-input {
    flex: 1;
    width: auto;
  }
}
</style>
