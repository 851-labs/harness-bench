import { HarnessError, type SessionModels } from "../core/index.js"
import { identifier, object, type Json, type Rpc } from "../core/rpc.js"

function choices(items: unknown): SessionModels["available"] {
  if (!Array.isArray(items)) return []
  return items.flatMap((item: Json) => {
    if (Array.isArray(item.options)) return choices(item.options)
    const id = identifier(item.value ?? item.modelId)
    return [{ id, name: typeof item.name === "string" ? item.name : id }]
  })
}

// A select option supersedes the older session/set_model API. Its configId
// is agent-defined and can differ from its category.
class Models {
  #configId: string | undefined
  #current: string | null = null
  #available: SessionModels["available"] = []
  #selecting: Promise<void> | undefined

  constructor(
    private readonly rpc: Rpc,
    private readonly sessionId: string,
    private readonly check: () => void,
  ) {}

  get catalog(): SessionModels | undefined {
    if (!this.#configId && !this.#available.length && !this.#current) return undefined
    const models = this
    return {
      get current() {
        return models.#current
      },
      get available() {
        return models.#available
      },
      select: (id) => this.select(id),
    }
  }

  get selecting() {
    return this.#selecting
  }

  update(state: Json) {
    const option = Array.isArray(state.configOptions)
      ? state.configOptions.find(
          (o: Json) => o.type === "select" && (o.category === "model" || o.id === "model"),
        )
      : undefined
    if (option) {
      this.#configId = identifier(option.id)
      this.#current = identifier(option.currentValue)
      this.#available = choices(option.options)
    } else if (state.models) {
      const models = object(state.models)
      this.#current = identifier(models.currentModelId)
      this.#available = choices(models.availableModels)
    }
  }

  async select(id: string) {
    this.check()
    if (this.#selecting) throw new HarnessError("busy", "A model change is already in progress")
    if (id === this.#current) return
    if (!this.catalog || !this.#available.some((item) => item.id === id))
      throw new HarnessError("agent", "ACP model is unavailable: " + id)
    this.#selecting = this.#change(id)
    try {
      await this.#selecting
    } finally {
      this.#selecting = undefined
    }
  }

  async #change(id: string) {
    const sessionId = this.sessionId
    if (this.#configId) {
      this.update(
        await this.rpc.call("session/set_config_option", {
          sessionId,
          configId: this.#configId,
          value: id,
        }),
      )
      if (this.#current !== id)
        throw new HarnessError("protocol", "Agent did not select the requested model")
    } else {
      await this.rpc.call("session/set_model", { sessionId, modelId: id })
      this.#current = id
    }
  }
}

export { Models }
