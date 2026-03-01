<script lang="ts">
  import { onMount } from "svelte";

  let password = "";
  let showPassword = false;
  let submitting = false;
  let errorMessage = "";
  let showError = false;

  function toggleVisibility() {
    showPassword = !showPassword;
  }

  async function handleLogin(e: Event) {
    e.preventDefault();
    submitting = true;
    showError = false;

    try {
      const res = await fetch("/api/login", {
        method: "POST",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify({ password }),
      });
      if (res.ok) {
        window.location.href = "/";
      } else {
        const data: { error?: string } = await res.json().catch(() => ({}));
        errorMessage = data.error || "Invalid password";
        showError = true;
      }
    } catch (err) {
      errorMessage = "Connection error: " + (err as Error).message;
      showError = true;
    }

    submitting = false;
  }

  onMount(async () => {
    try {
      const res = await fetch("/api/stats");
      if (res.ok) window.location.href = "/";
    } catch {
      // not authenticated
    }
  });
</script>

<div class="w-full max-w-sm mx-4">
  <div class="bg-surface-800 border border-gray-700/50 rounded-xl shadow-2xl p-8">
    <div class="flex flex-col items-center mb-8">
      <div class="w-14 h-14 bg-blue-600 rounded-2xl flex items-center justify-center text-2xl mb-4">
        <i class="fa-solid fa-bolt"></i>
      </div>
      <h1 class="text-xl font-semibold tracking-tight">Rustorrent</h1>
      <p class="text-xs text-gray-500 mt-1">Enter password to continue</p>
    </div>

    <form on:submit={handleLogin} class="space-y-4">
      <div>
        <label for="password" class="block text-xs text-gray-400 mb-1.5">Admin Password</label>
        <div class="relative">
          {#if showPassword}
            <input
              type="text"
              id="password"
              bind:value={password}
              autofocus
              required
              placeholder="Password"
              class="w-full bg-surface-700 border border-gray-600/40 rounded-lg px-4 py-2.5 text-sm text-gray-200 placeholder-gray-600 focus:outline-none focus:border-blue-500/50 focus:ring-1 focus:ring-blue-500/20 transition pr-10"
            />
          {:else}
            <input
              type="password"
              id="password"
              bind:value={password}
              autofocus
              required
              placeholder="Password"
              class="w-full bg-surface-700 border border-gray-600/40 rounded-lg px-4 py-2.5 text-sm text-gray-200 placeholder-gray-600 focus:outline-none focus:border-blue-500/50 focus:ring-1 focus:ring-blue-500/20 transition pr-10"
            />
          {/if}
          <button
            type="button"
            on:click={toggleVisibility}
            class="absolute right-3 top-1/2 -translate-y-1/2 text-gray-500 hover:text-gray-300 transition"
            tabindex={-1}
          >
            <i class="fa-solid {showPassword ? 'fa-eye-slash' : 'fa-eye'} text-xs"></i>
          </button>
        </div>
      </div>

      {#if showError}
        <div class="text-xs text-red-400 bg-red-500/10 border border-red-500/20 rounded-lg px-3 py-2">
          <i class="fa-solid fa-circle-exclamation mr-1"></i>
          <span>{errorMessage}</span>
        </div>
      {/if}

      <button
        type="submit"
        disabled={submitting}
        class="w-full bg-blue-600 hover:bg-blue-500 text-white text-sm font-medium py-2.5 rounded-lg transition flex items-center justify-center gap-2"
      >
        <i class="fa-solid fa-right-to-bracket"></i>
        <span>{submitting ? "Signing in..." : "Sign In"}</span>
      </button>
    </form>
  </div>
  <p class="text-center text-[10px] text-gray-700 mt-4">Secured by RUSTORRENT_ADMIN_PASSWORD</p>
</div>
