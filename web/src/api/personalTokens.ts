import { apiClient } from './client'

/**
 * Personal access tokens, served by the Access Gateway itself
 * (`/api/v1/me/tokens`). The DTOs mirror `contracts::auth::PersonalToken*`;
 * they are local until the generated SDK carries the gateway paths.
 */
export type PersonalTokenStatus = 'active' | 'expired' | 'revoked'

export interface PersonalToken {
  id: string
  name: string
  status: PersonalTokenStatus
  createdAt: string
  expiresAt: string
  lastUsedAt?: string | null
  revokedAt?: string | null
}

export interface PersonalTokenList {
  items: PersonalToken[]
}

export interface PersonalTokenCreate {
  /** 1..=120 characters, no control characters. */
  name: string
  /** 1..=90. */
  expiresInDays: number
}

/** The Keycloak authorization the browser navigates to; it returns to `/account/tokens?created=<id>` or `?error=<code>`. */
export interface PersonalTokenAuthorization {
  authorizationUrl: string
}

/** The `lwpat_` secret, returned once within 10 minutes of creation. */
export interface PersonalTokenSecret {
  id: string
  token: string
}

export const PERSONAL_TOKEN_MAX_DAYS = 90
const PATH = '/api/v1/me/tokens'
const JSON_BODY = { 'Content-Type': 'application/json' }

export function listPersonalTokens() {
  return apiClient.get<{ 200: PersonalTokenList }>({ url: PATH, responseType: 'json' })
}

export function createPersonalToken(body: PersonalTokenCreate) {
  return apiClient.post<{ 200: PersonalTokenAuthorization }>({ url: PATH, responseType: 'json', headers: JSON_BODY, body })
}

export function revealPersonalToken(id: string) {
  return apiClient.post<{ 200: PersonalTokenSecret }>({ url: `${PATH}/${encodeURIComponent(id)}/reveal`, responseType: 'json' })
}

export function revokePersonalToken(id: string) {
  return apiClient.delete<{ 204: void }>({ url: `${PATH}/${encodeURIComponent(id)}` })
}
