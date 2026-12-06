/** Session validation for the login flow. */
export class AuthService {
  verify(token: string): boolean {
    return token.length > 0;
  }
}

export function login(user: string, password: string): string {
  return `session:${user}:${password.length}`;
}

export function refreshToken(session: string): string {
  return `${session}:refreshed`;
}
