import type { HubDevice } from "../../../proto/ts";
import { guestsOpenKey, presenceKey, presencePrefix, registryKey } from "./types.ts";

/**
 * Durable Object KV persistence for each camera's paired device registry,
 * guest-join availability flag, and latest sealed device presence blobs.
 */
export class DeviceRegistryStore {
	private readonly guestsOpenCache = new Map<string, boolean>();
	private readonly storage: DurableObjectStorage;

	constructor(storage: DurableObjectStorage) {
		this.storage = storage;
	}

	async getDevices(camera: string): Promise<HubDevice[]> {
		if (!camera) return [];
		return (await this.storage.get<HubDevice[]>(registryKey(camera))) ?? [];
	}

	async findDevicePubKey(camera: string, deviceId: string): Promise<string | null> {
		const devices = await this.getDevices(camera);
		return devices.find((d) => d.id === deviceId)?.sig_pub ?? null;
	}

	async hasDevice(camera: string, deviceId: string): Promise<boolean> {
		const devices = await this.getDevices(camera);
		return devices.some((d) => d.id === deviceId);
	}

	/** List all cameras that currently include `deviceId` in their paired registry. */
	async camerasForDevice(deviceId: string): Promise<string[]> {
		const registries = await this.storage.list<HubDevice[]>({ prefix: "devices:" });
		const cameras: string[] = [];
		for (const [key, devices] of registries) {
			if (Array.isArray(devices) && devices.some((d) => d.id === deviceId)) {
				cameras.push(key.slice("devices:".length));
			}
		}
		cameras.sort((a, b) => a.localeCompare(b));
		return cameras;
	}

	/** Replace a camera's device registry, purge removed devices' presence, and return allowed device ids. */
	async replaceDevices(camera: string, devices: HubDevice[]): Promise<Set<string>> {
		const clean = devices
			.filter((d) => typeof d?.id === "string" && typeof d?.sig_pub === "string")
			.map((d) => ({ id: d.id, sig_pub: d.sig_pub }));

		await this.storage.put(registryKey(camera), clean);

		const allowed = new Set(clean.map((d) => d.id));
		const prefix = presencePrefix(camera);
		const stored = await this.storage.list({ prefix });
		const staleKeys = [...stored.keys()].filter((k) => !allowed.has(k.slice(prefix.length)));
		if (staleKeys.length > 0) {
			await this.storage.delete(staleKeys);
		}
		return allowed;
	}

	async isGuestsOpen(camera: string): Promise<boolean> {
		if (!camera) return false;
		const cached = this.guestsOpenCache.get(camera);
		if (cached !== undefined) return cached;
		const stored = (await this.storage.get<boolean>(guestsOpenKey(camera))) ?? false;
		this.guestsOpenCache.set(camera, stored);
		return stored;
	}

	async setGuestsOpen(camera: string, open: boolean): Promise<void> {
		this.guestsOpenCache.set(camera, open);
		await this.storage.put(guestsOpenKey(camera), open);
	}

	async savePresence(camera: string, deviceId: string, blob: string): Promise<void> {
		await this.storage.put(presenceKey(camera, deviceId), blob);
	}

	async listPresence(camera: string): Promise<Array<{ device: string; blob: string }>> {
		const prefix = presencePrefix(camera);
		const stored = await this.storage.list<string>({ prefix });
		const entries: Array<{ device: string; blob: string }> = [];
		for (const [key, blob] of stored) {
			entries.push({ device: key.slice(prefix.length), blob });
		}
		return entries;
	}
}
