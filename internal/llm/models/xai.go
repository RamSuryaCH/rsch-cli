package models

const (
	ProviderXAI ModelProvider = "xai"

	XAIGrok47 ModelID = "grok-4.7"
	XAIGrok46 ModelID = "grok-4.6"
	XAIGrok45 ModelID = "grok-4.5"
	XAIGrok43 ModelID = "grok-4.3"

	XAIGrok3Beta         ModelID = "grok-3-beta"
	XAIGrok3MiniBeta     ModelID = "grok-3-mini-beta"
	XAIGrok3FastBeta     ModelID = "grok-3-fast-beta"
	XAiGrok3MiniFastBeta ModelID = "grok-3-mini-fast-beta"
)

var XAIModels = map[ModelID]Model{
	XAIGrok47: {
		ID:                 XAIGrok47,
		Name:               "Grok 4.7",
		Provider:           ProviderXAI,
		APIModel:           "grok-4.7",
		CostPer1MIn:        2.0,
		CostPer1MInCached:  0.5,
		CostPer1MOut:       6.0,
		CostPer1MOutCached: 0,
		ContextWindow:      500_000,
		DefaultMaxTokens:   20_000,
	},
	XAIGrok46: {
		ID:                 XAIGrok46,
		Name:               "Grok 4.6",
		Provider:           ProviderXAI,
		APIModel:           "grok-4.6",
		CostPer1MIn:        2.0,
		CostPer1MInCached:  0.5,
		CostPer1MOut:       6.0,
		CostPer1MOutCached: 0,
		ContextWindow:      500_000,
		DefaultMaxTokens:   20_000,
	},
	XAIGrok45: {
		ID:                 XAIGrok45,
		Name:               "Grok 4.5",
		Provider:           ProviderXAI,
		APIModel:           "grok-4.5",
		CostPer1MIn:        2.0,
		CostPer1MInCached:  0.3,
		CostPer1MOut:       6.0,
		CostPer1MOutCached: 0,
		ContextWindow:      500_000,
		DefaultMaxTokens:   20_000,
	},
	XAIGrok43: {
		ID:                 XAIGrok43,
		Name:               "Grok 4.3",
		Provider:           ProviderXAI,
		APIModel:           "grok-4.3",
		CostPer1MIn:        1.25,
		CostPer1MInCached:  0.2,
		CostPer1MOut:       2.5,
		CostPer1MOutCached: 0,
		ContextWindow:      1_000_000,
		DefaultMaxTokens:   20_000,
	},
	XAIGrok3Beta: {
		ID:                 XAIGrok3Beta,
		Name:               "Grok3 Beta",
		Provider:           ProviderXAI,
		APIModel:           "grok-3-beta",
		CostPer1MIn:        3.0,
		CostPer1MInCached:  0,
		CostPer1MOut:       15,
		CostPer1MOutCached: 0,
		ContextWindow:      131_072,
		DefaultMaxTokens:   20_000,
	},
	XAIGrok3MiniBeta: {
		ID:                 XAIGrok3MiniBeta,
		Name:               "Grok3 Mini Beta",
		Provider:           ProviderXAI,
		APIModel:           "grok-3-mini-beta",
		CostPer1MIn:        0.3,
		CostPer1MInCached:  0,
		CostPer1MOut:       0.5,
		CostPer1MOutCached: 0,
		ContextWindow:      131_072,
		DefaultMaxTokens:   20_000,
	},
	XAIGrok3FastBeta: {
		ID:                 XAIGrok3FastBeta,
		Name:               "Grok3 Fast Beta",
		Provider:           ProviderXAI,
		APIModel:           "grok-3-fast-beta",
		CostPer1MIn:        5,
		CostPer1MInCached:  0,
		CostPer1MOut:       25,
		CostPer1MOutCached: 0,
		ContextWindow:      131_072,
		DefaultMaxTokens:   20_000,
	},
	XAiGrok3MiniFastBeta: {
		ID:                 XAiGrok3MiniFastBeta,
		Name:               "Grok3 Mini Fast Beta",
		Provider:           ProviderXAI,
		APIModel:           "grok-3-mini-fast-beta",
		CostPer1MIn:        0.6,
		CostPer1MInCached:  0,
		CostPer1MOut:       4.0,
		CostPer1MOutCached: 0,
		ContextWindow:      131_072,
		DefaultMaxTokens:   20_000,
	},
}
