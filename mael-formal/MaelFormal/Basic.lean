namespace MaelFormal

inductive Val where
  | str : String -> Val
  | num : Int -> Val
  | bool : Bool -> Val
  | null : Val
  | arr : List Val -> Val
deriving Repr

mutual
  def valEq : Val -> Val -> Bool
    | .str left, .str right => left = right
    | .num left, .num right => left = right
    | .bool left, .bool right => left = right
    | .null, .null => true
    | .arr left, .arr right => valListEq left right
    | _, _ => false

  def valListEq : List Val -> List Val -> Bool
    | [], [] => true
    | left :: leftRest, right :: rightRest => valEq left right && valListEq leftRest rightRest
    | _, _ => false
end

inductive Ty where
  | string
  | number
  | boolean
  | null
  | any
  | array : Ty -> Ty
deriving DecidableEq, Repr

def Val.ty : Val -> Ty
  | .str _ => .string
  | .num _ => .number
  | .bool _ => .boolean
  | .null => .null
  | .arr [] => .array .any
  | .arr (head :: _) => .array head.ty

def typeCompatible (left right : Ty) : Bool :=
  left = right || left = .any || right = .any

inductive Status where
  | proposed
  | completed
  | failed
deriving DecidableEq, Repr

inductive Quantifier where
  | exists
  | none
  | forall
  | count
deriving DecidableEq, Repr

inductive PredicateOp where
  | eq
  | neq
  | gt
  | gte
  | lt
  | lte
  | inList
  | notInList
  | exists
  | notExists
deriving DecidableEq, Repr

inductive Effect where
  | allow
  | block
  | warn
  | requireHumanApproval
deriving DecidableEq, Repr

inductive Decision where
  | allow
  | block
  | warn
  | requireHumanApproval
deriving DecidableEq, Repr

structure CountCompare where
  op : PredicateOp
  rhs : Int
deriving DecidableEq, Repr

def lookup? [DecidableEq α] (key : α) : List (α × β) -> Option β
  | [] => none
  | (candidate, value) :: rest =>
      if candidate = key then some value else lookup? key rest

def contains [DecidableEq α] (value : α) (values : List α) : Bool :=
  values.any (fun candidate => candidate = value)

def containsVal (value : Val) (values : List Val) : Bool :=
  values.any (fun candidate => valEq candidate value)

def allBool (values : List α) (p : α -> Bool) : Bool :=
  values.all p

def anyBool (values : List α) (p : α -> Bool) : Bool :=
  values.any p

def countBool (values : List α) (p : α -> Bool) : Nat :=
  values.foldl (fun acc value => if p value then acc + 1 else acc) 0

end MaelFormal
